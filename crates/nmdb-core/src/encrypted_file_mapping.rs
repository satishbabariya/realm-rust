//! Port of `upstream/src/realm/util/encrypted_file_mapping.cpp`: encrypted files.
//!
//! File format: data is split in 4096-byte pages; every 64 data pages are preceded by one 4096-byte page of
//! 64-byte `IVTable`s `{ u32 iv1; u8 hmac1[28]; u32 iv2; u8 hmac2[28]; }`.
//! A page is encrypted with AES-256-CBC, the key `key[0..32]`, and the IV
//! `iv1 (4 bytes) || data_pos (8 bytes, little endian) || 0 (4 bytes)`, and
//! authenticated with HMAC-SHA224 keyed by `key[32..64]` over the
//! ciphertext. Writing copies `(iv1, hmac1)` to `(iv2, hmac2)` and bumps
//! `iv1` (skipping 0, which means "never written"). The IVs are counters, so
//! two identical write sequences produce identical files.
//!
//! An [`EncryptedFile`] has the decrypted pages of all its mappings, and a mutex for all of them, because the mappings change
//! each other. An [`EncryptedFileMapping`] is one of them.
//!
//! Deviations: a flush syncs between the IVs and the pages (see `do_flush`), and a page that is not part of a mapping is a panic
//! and not undefined behaviour.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, MutexGuard, OnceLock, PoisonError};

use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, InnerIvInit, KeyInit};
use aes::Aes256;

use crate::abi::layout as L;
use crate::backtrace::backtrace_text;
use crate::db::WriteMonitor;
use crate::error::{noexcept, Error};
use crate::file::{self, Access as FileAccess};
use crate::sha_crypto::hmac_sha224;
use crate::throw::{format, Class};
use crate::types::Printable;

const PAGE: usize = 4096; // encryption_page_size
const PAGES_PER_BLOCK: usize = 64; // encryption_page_size / sizeof(IVTable)
const IVT: usize = 64; // sizeof(IVTable)

/// `AESCryptor::ReadResult`
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadResult {
    Eof,
    Uninitialized,
    InterruptedFirstWrite,
    StaleHmac,
    Failed,
    Success,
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

// --- Cryptor ----------------------------------------------------------------

type Hmac = [u8; 28];
type Page = [u8; PAGE];
/// The bytes of a cipher key and a HMAC key.
type Key = [u8; 64];

/// A decrypted page in memory. The nodes in it are read without the mutex, and a node starts at a multiple of 8.
pub(crate) type PageWords = [AtomicU64; PAGE / 8];

/// The counter of a page and the HMAC of what was encrypted with it. No page was written with
/// counter 0.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Iv {
    counter: u32,
    hmac: Hmac,
}

impl Iv {
    const NONE: Iv = Iv { counter: 0, hmac: [0; 28] };

    fn of_bytes(bytes: &[u8]) -> Self {
        let (counter, hmac) = bytes.split_at(4);
        Iv {
            counter: u32::from_le_bytes(counter.try_into().expect("the counter has 4 bytes")),
            hmac: hmac.try_into().expect("the HMAC has 28 bytes"),
        }
    }
}

/// `IVTable`: those of a page, and those of the write before.
#[derive(Clone, Copy, PartialEq, Eq)]
struct IvTable {
    current: Iv,
    previous: Iv,
}

impl IvTable {
    const NONE: IvTable = IvTable { current: Iv::NONE, previous: Iv::NONE };

    fn of_bytes(bytes: &[u8]) -> Self {
        let (current, previous) = bytes.split_at(IVT / 2);
        IvTable { current: Iv::of_bytes(current), previous: Iv::of_bytes(previous) }
    }

    fn to_bytes(self) -> [u8; IVT] {
        let mut bytes = [0; IVT];
        for (bytes, iv) in bytes.chunks_exact_mut(IVT / 2).zip([self.current, self.previous]) {
            bytes[..4].copy_from_slice(&iv.counter.to_le_bytes());
            bytes[4..].copy_from_slice(&iv.hmac);
        }
        bytes
    }
}

/// `AESCryptor`: reads and writes the encrypted pages of a file.
struct Cryptor {
    file: Arc<std::fs::File>,
    cipher: Aes256,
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
    /// A page before it is decrypted, or after it is encrypted.
    buffer: Box<Page>,
}

/// Compares in a time that does not depend on the bytes.
fn constant_time_equals(a: &Hmac, b: &Hmac) -> bool {
    a.iter().zip(b).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// Stores a word if it differs. Other threads can read nodes in the same page at this time. Those do not change, so this does
/// not write to them. C++ copies all bytes.
fn store_change(dst: &AtomicU64, word: u64) {
    if dst.load(Ordering::Relaxed) != word {
        dst.store(word, Ordering::Relaxed);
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

impl Cryptor {
    fn new(key: &Key, file: Arc<std::fs::File>) -> Self {
        Cryptor {
            file,
            cipher: Aes256::new_from_slice(&key[..32]).expect("the first half of the key has 32 bytes"),
            key: *key,
            iv_buffer: Vec::new(),
            iv_buffer_cache: Vec::new(),
            iv_blocks_read: Vec::new(),
            interrupted: Vec::new(),
            unsynced: HashMap::new(),
            buffer: Box::new([0; PAGE]),
        }
    }

    /// Makes room for the blocks with the IVs of `data_size` bytes of data.
    fn set_data_size(&mut self, data_size: i64) {
        let num_blocks = block_count(data_size).max(self.iv_blocks_read.len());
        self.iv_blocks_read.resize(num_blocks, false); // Throws
    }

    /// The IVs of a page, which are also put in the cache. They are read from the file again if
    /// `refetch` is true.
    fn get_iv_table(&mut self, data_pos: i64, refetch: bool) -> Result<IvTable, Error> {
        let ndx = page_index(data_pos);
        if refetch || !self.iv_blocks_read[ndx / PAGES_PER_BLOCK] {
            self.read_iv_block(data_pos)?;
        }
        self.iv_buffer_cache[ndx] = self.iv_buffer[ndx];
        Ok(self.iv_buffer[ndx])
    }

    /// Reads the block with the IVs of a page. What is behind the end of the file stays as it is.
    fn read_iv_block(&mut self, data_pos: i64) -> Result<(), Error> {
        let block = block_index(data_pos);
        let mut bytes = [0; PAGE];
        let len = file::read_at(&self.file, iv_table_block_pos(data_pos), &mut bytes)?;
        let end = (block + 1) * PAGES_PER_BLOCK;
        if end > self.iv_buffer.len() {
            self.iv_buffer.resize(end, IvTable::NONE); // Throws
            self.iv_buffer_cache.resize(end, IvTable::NONE); // Throws
        }
        let tables = &mut self.iv_buffer[block * PAGES_PER_BLOCK..][..PAGES_PER_BLOCK];
        for (table, bytes) in tables.iter_mut().zip(bytes[..len].chunks_exact(IVT)) {
            *table = IvTable::of_bytes(bytes);
        }
        self.iv_blocks_read[block] = true;
        Ok(())
    }

    /// The HMAC of the encrypted page.
    fn calculate_hmac(&self) -> Hmac {
        let key = self.key[32..].try_into().expect("the second half of the key has 32 bytes");
        hmac_sha224(&*self.buffer, key)
    }

    /// Whether the IVs of a page in the file differ from those in the cache, which is then updated.
    fn refresh_iv(&mut self, page_ndx: usize) -> Result<bool, Error> {
        if !self.iv_blocks_read[page_ndx / PAGES_PER_BLOCK] {
            self.read_iv_block((page_ndx as i64).wrapping_mul(PAGE as i64))?;
        }
        let table = self.iv_buffer[page_ndx];
        Ok(core::mem::replace(&mut self.iv_buffer_cache[page_ndx], table) != table)
    }

    /// Reads and decrypts a page. If that fails, another process may have written the page after this one read its IV, or be
    /// about to write it. So this tries again until the result is good, or until the IVs and the page are the same several times
    /// and nothing was written, for at most 5 seconds.
    ///
    /// C++ does not read the IV again if no page was written for some time, and it gives up after 20 changes. Both happen when
    /// several processes write a lot.
    fn read(&mut self, pos: i64, dst: &PageWords, observer: Option<&WriteMonitor>) -> Result<ReadResult, Error> {
        const IDENTICAL_READS: usize = 6;
        if let (ReadResult::Success, _) = self.attempt_read(pos, dst, false)? {
            return Ok(ReadResult::Success);
        }

        let now = crate::db::monotonic_nanos;
        let start = now();
        let mut retry_count = 0usize;
        let mut last = None;
        let mut num_identical_reads = 0usize;
        loop {
            let (result, page_hmac) = self.attempt_read(pos, dst, true)?;
            if let ReadResult::Success = result {
                return Ok(result);
            }
            let current = Some((self.iv_buffer[page_index(pos)], page_hmac));
            num_identical_reads = if last == current { num_identical_reads + 1 } else { 1 };
            last = current;
            retry_count += 1;

            let nothing_was_written = observer.is_none_or(WriteMonitor::no_concurrent_writer_seen); // Throws
            let is_final = matches!(result, ReadResult::Eof | ReadResult::Uninitialized)
                || (nothing_was_written && num_identical_reads >= IDENTICAL_READS);
            if is_final {
                // What is in memory is not what the file has, whatever happens to the file.
                self.iv_buffer_cache[page_index(pos)] = IvTable::NONE;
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

    /// Reads and decrypts a page. Also returns the HMAC of what was read. `dst` only changes if this succeeds.
    fn attempt_read(&mut self, pos: i64, dst: &PageWords, refetch: bool) -> Result<(ReadResult, Hmac), Error> {
        let table = self.get_iv_table(pos, refetch)?;
        if table.current.counter == 0 {
            return Ok((ReadResult::Uninitialized, [0; 28]));
        }
        if self.read_page(pos)? < PAGE {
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
                let is_zero = self.buffer.iter().all(|&byte| byte == 0);
                return Ok((if is_zero { ReadResult::StaleHmac } else { ReadResult::Failed }, page_hmac));
            }
            // The write with the current IV never happened, or it has not happened yet. In that case the page changes without
            // another change of the IVs. So the cache must differ from what is in the file, or `refresh_iv` would say that
            // the page is still up to date, as it does in C++.
            self.iv_buffer[ndx].current = table.previous;
            self.iv_buffer_cache[ndx] = self.iv_buffer[ndx];
            counter = table.previous.counter;
            self.note_interrupted(ndx);
        }

        self.decrypt(pos, counter, dst);
        Ok((ReadResult::Success, page_hmac))
    }

    fn note_interrupted(&mut self, page_ndx: usize) {
        if !self.interrupted.contains(&page_ndx) {
            self.interrupted.push(page_ndx);
        }
    }

    /// Reads an encrypted page into the buffer. Returns the number of bytes.
    fn read_page(&mut self, pos: i64) -> Result<usize, Error> {
        file::read_at(&self.file, data_pos_to_file_pos(pos), &mut *self.buffer)
    }

    /// Encrypts a page with the next IV, and writes the IVs. [`write_page`](Self::write_page) must come next, or
    /// [`note_unwritten`](Self::note_unwritten). Returns whether the file has an older version of the page.
    fn write_iv(&mut self, pos: i64, src: &PageWords, marker: Option<&WriteMonitor>) -> Result<bool, Error> {
        let ndx = page_index(pos);
        let mut table = self.get_iv_table(pos, false)?;
        // A page can always be read, as it has the current or the previous IV. If a process was killed after it wrote the IV, the
        // page has the previous one, which must stay then. C++ replaces it, so that a second crash destroys the page.
        if let Some(n) = self.interrupted.iter().position(|&page| page == ndx) {
            if self.read_page(pos)? < PAGE || !constant_time_equals(&self.calculate_hmac(), &table.current.hmac) {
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
            self.encrypt(pos, table.current.counter, src);
            table.current.hmac = self.calculate_hmac();
            if table.current.hmac != table.previous.hmac {
                break;
            }
        }
        self.iv_buffer[ndx] = table;
        marked(marker, pos, || file::write_at(&self.file, iv_table_pos(pos), &table.to_bytes()))?;
        Ok(has_older)
    }

    /// Writes a page after [`write_iv`](Self::write_iv). `src` must have the same bytes as then.
    fn write_page(&mut self, pos: i64, src: &PageWords, marker: Option<&WriteMonitor>) -> Result<(), Error> {
        let ndx = page_index(pos);
        let table = self.iv_buffer[ndx];
        self.encrypt(pos, table.current.counter, src);
        marked(marker, pos, || file::write_at(&self.file, data_pos_to_file_pos(pos), &*self.buffer))?;
        self.iv_buffer_cache[ndx] = table;
        Ok(())
    }

    /// The file can have the previous IV for a page, as if the process had ended before it wrote the page.
    fn note_unwritten(&mut self, pos: i64) {
        let ndx = page_index(pos);
        self.note_interrupted(ndx);
        self.unsynced.insert(ndx, Unsynced::Replaced);
    }

    /// Waits until all is on the disk that was written.
    fn sync_data(&mut self) -> Result<(), Error> {
        file::sync_data_of(&self.file)?;
        self.unsynced.clear();
        Ok(())
    }

    fn iv(pos: i64, counter: u32) -> [u8; 16] {
        let mut iv = [0; 16];
        iv[..4].copy_from_slice(&counter.to_le_bytes());
        iv[4..12].copy_from_slice(&pos.to_le_bytes());
        iv
    }

    /// Encrypts a page into the buffer.
    fn encrypt(&mut self, pos: i64, counter: u32, src: &PageWords) {
        for (bytes, word) in self.buffer.chunks_exact_mut(8).zip(src) {
            bytes.copy_from_slice(&word.load(Ordering::Relaxed).to_ne_bytes());
        }
        let mut mode = cbc::Encryptor::inner_iv_init(&self.cipher, &Self::iv(pos, counter).into());
        mode.encrypt_blocks(aes::Block::slice_as_chunks_mut(&mut *self.buffer).0);
    }

    /// Decrypts the page in the buffer.
    fn decrypt(&mut self, pos: i64, counter: u32, dst: &PageWords) {
        let mut mode = cbc::Decryptor::inner_iv_init(&self.cipher, &Self::iv(pos, counter).into());
        mode.decrypt_blocks(aes::Block::slice_as_chunks_mut(&mut *self.buffer).0);
        for (word, bytes) in dst.iter().zip(self.buffer.chunks_exact(8)) {
            store_change(word, u64::from_ne_bytes(bytes.try_into().expect("a word has 8 bytes")));
        }
    }
}

// --- State -------------------------------------------------------------------

/// The decrypted pages of a mapping.
struct Mapping {
    /// The mappings of a file have different ones.
    id: u64,
    first_page: usize,
    pages: &'static [PageWords],
    /// For each page the bits of its state.
    states: Vec<u8>,
}

impl Mapping {
    fn has_state(&self, page: usize, bits: u8) -> bool {
        self.states[page] & bits != 0
    }

    fn change_state(&mut self, page: usize, clear: u8, set: u8) {
        self.states[page] = self.states[page] & !clear | set;
    }

    /// The index in this mapping of a page in the file, if it has that.
    fn index_of(&self, page_in_file: usize) -> Option<usize> {
        let page = page_in_file.checked_sub(self.first_page)?;
        (page < self.states.len()).then_some(page)
    }

    /// The position of a page in the data of the file.
    fn page_pos(&self, page: usize) -> i64 {
        (page.wrapping_add(self.first_page) as i64).wrapping_mul(PAGE as i64)
    }

    /// The index in this mapping of the page at an address, and the position of the address in that.
    fn find(&self, addr: *const u8) -> (usize, usize) {
        let offset = addr.addr().wrapping_sub(self.pages.as_ptr().addr());
        (offset / PAGE, offset % PAGE)
    }
}

/// What the mutex of a file protects. The functions get the index of the mapping that they are for.
struct State {
    cryptor: Cryptor,
    mappings: Vec<Mapping>,
    next_id: u64,
}

impl State {
    /// The other mappings that have a page of this one, with its index in them.
    fn others_with(&self, this: usize, page: usize) -> Vec<(usize, usize)> {
        let page_in_file = page + self.mappings[this].first_page;
        let others = self.mappings.iter().enumerate().filter(|(other, _)| *other != this);
        others.filter_map(|(other, mapping)| Some((other, mapping.index_of(page_in_file)?))).collect()
    }

    /// Copies `size` bytes of a page to the same place in another mapping.
    fn copy_page(&self, (from, from_page): (usize, usize), (to, to_page): (usize, usize), offset: usize, size: usize) {
        // Whole words, as a node starts at a multiple of 8.
        let words = offset / 8..(offset + size).div_ceil(8);
        let from = &self.mappings[from].pages[from_page][words.clone()];
        let to = &self.mappings[to].pages[to_page][words];
        for (to, from) in to.iter().zip(from) {
            store_change(to, from.load(Ordering::Relaxed));
        }
    }

    /// Copies a page from another mapping that has it, if there is one. Returns whether it did.
    fn copy_up_to_date_page(&mut self, this: usize, page: usize) -> bool {
        let has_all = |&(other, page): &(usize, usize)| {
            let other = &self.mappings[other];
            !other.has_state(page, WRITABLE | INCOMPLETE) && other.has_state(page, UP_TO_DATE)
        };
        let Some(other) = self.others_with(this, page).into_iter().find(has_all) else { return false };
        self.copy_page(other, (this, page), 0, PAGE);
        self.mappings[this].change_state(page, STALE_IV | INCOMPLETE, UP_TO_DATE);
        true
    }

    /// Compares the IVs of a page that can be stale with the file, for all mappings. Returns
    /// whether the page is up to date.
    fn check_possibly_stale_page(&mut self, this: usize, page: usize) -> Result<bool, Error> {
        if !self.mappings[this].has_state(page, STALE_IV) {
            return Ok(false);
        }
        let page_in_file = page + self.mappings[this].first_page;
        let did_change = self.cryptor.refresh_iv(page_in_file)?;
        for mapping in &mut self.mappings {
            if let Some(page) = mapping.index_of(page_in_file) {
                if mapping.has_state(page, STALE_IV) {
                    mapping.change_state(page, STALE_IV, if did_change { 0 } else { UP_TO_DATE });
                }
            }
        }
        Ok(!did_change)
    }

    /// `DecryptionFailed(..)`
    fn decryption_error(&self, this: usize, page: usize, message: &[u8]) -> Error {
        let size = match file::size_of(&self.cryptor.file) {
            Ok(size) => size,
            Err(error) => return error,
        };
        let values = [
            Printable::uint((page + self.mappings[this].first_page) as u64),
            Printable::uint(size as u64),
            Printable::bytes(message),
        ];
        decryption_failed(&format(c"page %1 in file of size %2 %3", &values))
    }

    /// Makes a page up to date. It needs no data in the file if it will be modified.
    fn refresh_page(
        &mut self,
        this: usize,
        page: usize,
        to_modify: bool,
        observer: Option<&WriteMonitor>,
    ) -> Result<(), Error> {
        if self.copy_up_to_date_page(this, page) || self.check_possibly_stale_page(this, page)? {
            return Ok(());
        }

        // The cache of the IVs gets those of this page now. The other mappings can have an older page, for which a comparison
        // with the cache says nothing then. C++ forgets this, and later takes the older page for the current one.
        let others = self.others_with(this, page);
        for &(other, other_page) in &others {
            self.mappings[other].change_state(other_page, STALE_IV, 0);
        }
        let mapping = &self.mappings[this];
        let result = self.cryptor.read(mapping.page_pos(page), &mapping.pages[page], observer)?;
        let problem: &[u8] = match result {
            ReadResult::Failed => {
                let problem = b"failed the HMAC check. Either the encryption key is incorrect or data is corrupted";
                return Err(self.decryption_error(this, page, problem));
            }
            ReadResult::Eof => b"is out of bounds",
            ReadResult::Uninitialized => b"has never been written to",
            ReadResult::InterruptedFirstWrite => b"has never been successfully written to, but a write was begun",
            ReadResult::StaleHmac | ReadResult::Success => b"",
        };
        if !problem.is_empty() && !to_modify {
            return Err(self.decryption_error(this, page, problem));
        }
        let has_other_changes = others.iter().any(|&(other, page)| self.mappings[other].has_state(page, DIRTY));
        let set = UP_TO_DATE | if has_other_changes { INCOMPLETE } else { 0 };
        self.mappings[this].change_state(page, INCOMPLETE, set);
        Ok(())
    }

    /// Copies changed bytes of a page to the other mappings.
    fn write_and_update_all(&mut self, this: usize, page: usize, offset: usize, size: usize) {
        for (other, other_page) in self.others_with(this, page) {
            if self.mappings[other].has_state(other_page, UP_TO_DATE) {
                self.copy_page((this, page), (other, other_page), offset, size);
            } else if self.mappings[other].has_state(other_page, STALE_IV) {
                self.copy_page((this, page), (other, other_page), 0, PAGE);
                self.mappings[other].change_state(other_page, STALE_IV | INCOMPLETE, UP_TO_DATE);
            }
        }
        self.mappings[this].change_state(page, WRITABLE, DIRTY);
    }

    /// Writes the changed pages. After an error, those that are not written are still marked as changed.
    ///
    /// If the power fails, each of the blocks written since the last sync is on the disk or not. A page can be read with its current
    /// IV or the previous one, so the disk must have the new IV before the page changes, and the new page before the IV changes once
    /// more. C++ does not wait for that, and a power failure can destroy the file.
    fn do_flush(&mut self, this: usize, marker: Option<&WriteMonitor>) -> Result<(), Error> {
        let mapping = &self.mappings[this];
        let dirty: Vec<usize> = (0..mapping.states.len()).filter(|&page| mapping.has_state(page, DIRTY)).collect();
        let was_replaced =
            |page: &usize| self.cryptor.unsynced.get(&(page + mapping.first_page)) == Some(&Unsynced::Replaced);
        if dirty.iter().any(was_replaced) {
            self.cryptor.sync_data()?;
        }

        let mut num_written = 0;
        let result = self.write_pages(this, &dirty, marker, &mut num_written);
        if result.is_err() {
            for &page in &dirty[num_written..] {
                self.cryptor.note_unwritten(self.mappings[this].page_pos(page));
            }
        }
        result
    }

    /// The part of [`do_flush`](Self::do_flush) that writes. Counts the pages that are written.
    fn write_pages(
        &mut self,
        this: usize,
        dirty: &[usize],
        marker: Option<&WriteMonitor>,
        num_written: &mut usize,
    ) -> Result<(), Error> {
        let mut replaces = false;
        let mut states = Vec::with_capacity(dirty.len());
        for &page in dirty {
            let mapping = &self.mappings[this];
            let has_older = self.cryptor.write_iv(mapping.page_pos(page), &mapping.pages[page], marker)?;
            let page = page + mapping.first_page;
            // What was new since the last sync has nothing to lose either, but only two versions of it can be read.
            replaces |= has_older && !self.cryptor.unsynced.contains_key(&page);
            states.push((page, if has_older { Unsynced::Replaced } else { Unsynced::New }));
        }
        if replaces {
            self.cryptor.sync_data()?;
        }
        self.cryptor.unsynced.extend(states);
        for &page in dirty {
            let mapping = &mut self.mappings[this];
            self.cryptor.write_page(mapping.page_pos(page), &mapping.pages[page], marker)?;
            *num_written += 1;
            mapping.change_state(page, DIRTY, 0);
            for (other, other_page) in self.others_with(this, page) {
                let other = &mut self.mappings[other];
                if other.has_state(other_page, INCOMPLETE) {
                    other.change_state(other_page, UP_TO_DATE | STALE_IV | INCOMPLETE, 0);
                }
            }
        }
        Ok(())
    }
}

// --- EncryptedFile -----------------------------------------------------------

/// `EncryptedFile`: what the mappings of an encrypted file share.
pub(crate) struct EncryptedFile(std::sync::Mutex<State>);

impl EncryptedFile {
    pub(crate) fn new(key: &Key, file: Arc<std::fs::File>) -> Self {
        EncryptedFile(std::sync::Mutex::new(State {
            cryptor: Cryptor::new(key, file),
            mappings: Vec::new(),
            next_id: 0,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `get_key()`
    pub(crate) fn key(&self) -> [u8; 64] {
        self.lock().cryptor.key
    }

    /// Adds a mapping of a part of the file, which starts with a page. The mapping has the pages until it is dropped.
    pub(crate) fn add_mapping(
        self: &Arc<Self>,
        file_offset: i64,
        pages: &'static [PageWords],
        access: FileAccess,
    ) -> Box<EncryptedFileMapping> {
        let mut state = self.lock();
        state.cryptor.set_data_size(file_offset.wrapping_add((pages.len() * PAGE) as i64)); // Throws
        let id = state.next_id;
        state.next_id += 1;
        let (first_page, states) = (page_index(file_offset), vec![0; pages.len()]);
        state.mappings.push(Mapping { id, first_page, pages, states }); // Throws
        let (observer, marker) = (OnceLock::new(), OnceLock::new());
        Box::new(EncryptedFileMapping { file: self.clone(), id, access, observer, marker })
    }

    /// Every page has to be compared with the file before it is used again, unless it is being written.
    pub(crate) fn mark_data_as_possibly_stale(&self) {
        let mut state = self.lock();
        state.cryptor.iv_blocks_read.fill(false);
        for page_state in state.mappings.iter_mut().flat_map(|mapping| &mut mapping.states) {
            if *page_state & UP_TO_DATE != 0 && *page_state & (DIRTY | WRITABLE) == 0 {
                *page_state = *page_state & !UP_TO_DATE | STALE_IV;
            }
        }
    }
}

// --- EncryptedFileMapping ------------------------------------------------------

/// `EncryptedFileMapping`: decrypted pages of a file in memory, which the file has in its state.
pub struct EncryptedFileMapping {
    file: Arc<EncryptedFile>,
    id: u64,
    access: FileAccess,
    /// Finds out about writes of others.
    observer: OnceLock<Arc<WriteMonitor>>,
    /// Tells others about writes.
    marker: OnceLock<Arc<WriteMonitor>>,
}

/// `~EncryptedFileMapping()`: writes the changed pages. An error is lost, so who has to know of it calls `flush` before. C++ ends the
/// process then.
impl Drop for EncryptedFileMapping {
    fn drop(&mut self) {
        noexcept(|| {
            let (mut state, this) = self.lock();
            if self.access == FileAccess::ReadWrite {
                let _ = state.do_flush(this, self.marker());
            }
            state.mappings.remove(this);
        });
    }
}

impl EncryptedFileMapping {
    /// The mapping at an address.
    ///
    /// # Safety
    /// `this` must be a constructed mapping that exists during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a EncryptedFileMapping {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    /// The state of the file, and the index of this mapping in it.
    fn lock(&self) -> (MutexGuard<'_, State>, usize) {
        let state = self.file.lock();
        let this = state.mappings.iter().position(|mapping| mapping.id == self.id);
        (state, this.expect("the file has all mappings that exist"))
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

    fn marker(&self) -> Option<&WriteMonitor> {
        self.marker.get().map(|marker| &**marker)
    }

    pub(crate) fn flush(&self) -> Result<(), Error> {
        let (mut state, this) = self.lock();
        state.do_flush(this, self.marker())
    }

    pub(crate) fn sync(&self) -> Result<(), Error> {
        let (mut state, this) = self.lock();
        state.do_flush(this, self.marker())?;
        file::sync_all_of(&state.cryptor.file)?;
        state.cryptor.unsynced.clear();
        Ok(())
    }

    /// Marks bytes as changed.
    pub(crate) fn write_barrier(&self, addr: *const u8, size: usize) {
        let (mut state, this) = self.lock();
        let (mut page, mut offset) = state.mappings[this].find(addr);
        let mut size = size;
        while size > 0 {
            let bytes_in_page = size.min(PAGE - offset);
            state.write_and_update_all(this, page, offset, bytes_in_page);
            size -= bytes_in_page;
            offset = 0;
            page += 1;
        }
    }

    /// Makes bytes up to date, and also opens their pages for writing if `to_modify` is true.
    pub(crate) fn read_barrier(&self, addr: *const u8, size: usize, to_modify: bool) -> Result<(), Error> {
        let (mut state, this) = self.lock();
        let (first, offset) = state.mappings[this].find(addr);
        for page in first..first + (offset + size).div_ceil(PAGE) {
            if !state.mappings[this].has_state(page, UP_TO_DATE) {
                state.refresh_page(this, page, to_modify, self.observer.get().map(|observer| &**observer))?;
            }
            if to_modify {
                state.mappings[this].change_state(page, 0, WRITABLE);
            }
        }
        Ok(())
    }

    /// Gives the mapping more pages, at the same address. It has them until it is dropped.
    pub(crate) fn extend_to(&self, pages: &'static [PageWords]) {
        let (mut state, this) = self.lock();
        let mapping = &mut state.mappings[this];
        mapping.states.resize(pages.len(), 0); // Throws
        mapping.pages = pages;
        let end = mapping.page_pos(pages.len());
        state.cryptor.set_data_size(end); // Throws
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
