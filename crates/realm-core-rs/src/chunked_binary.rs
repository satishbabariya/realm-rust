//! Port of `upstream/src/realm/chunked_binary.cpp`: the out-of-line members
//! of `ChunkedBinaryData` (`iterator`, `size`, `is_null`, `empty`,
//! `operator[]`, `hex_dump`, `write_to`, `copy_to`, `get_first_chunk`) and
//! the `util::hex_dump<char>` template instance it emits (only this object
//! does; it stays private here).
//!
//! `ChunkedBinaryData` is a single `BinaryIterator m_begin` (48 bytes:
//! `bool m_end_of_data`, `const BinaryColumn* m_binary_col`, `m_ndx`,
//! `m_pos`, `BinaryData m_binary`). Every member walks a copy with the
//! inlined `BinaryIterator::get_next()`, which asks the column
//! (`BinaryColumn::get_at(ndx, pos)`, column_binary.rs) for the next chunk
//! or returns `m_binary` once.
//!
//! `hex_dump` streams each byte as `setw(2) << setfill('0') << hex <<
//! uppercase << int64_t(byte)`, separated by `separator`, into an
//! ostringstream (library constructor; normal-path buffer freed the inlined
//! way), and appends each chunk's dump to the result (`_M_append` growth).
//! `copy_to` is the inlined `AppendBuffer<char>::resize(size())` (the
//! `Buffer` growth of load_file.rs: x1.5, zeroed `new char[]`, copy of the
//! used bytes, `delete[]`) followed by the chunk copies.
//! `get_first_chunk`'s REALM_ASSERT is compiled out in this build.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};

use crate::abi::layout as L;
use crate::char_buffer::AppendBuffer;
use crate::column_binary::{binary_column_get_at, BinaryData};
use crate::cxx::{CxxObj, PendingException, StdStringObj};
use crate::exceptions::runtime_error_c1;
use crate::global_key::{ios_of, set_fill, set_flags_field, set_width};
use crate::serializer::{s_append, s_bytes};
use crate::to_string::{
    destroy_ostringstream, ostream_insert, ostream_insert_long, ostringstream_ctor, ostringstream_str,
    release_ostringstream_buf,
};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

const _: () = assert!(
    L::ChunkedBinaryData_SIZE == L::BinaryIterator_SIZE
        && L::BinaryIterator_SIZE == 48
        && L::BinaryIterator_m_end_of_data == 0
        && L::BinaryIterator_m_binary_col == 8
        && L::BinaryIterator_m_ndx == 16
        && L::BinaryIterator_m_pos == 24
        && L::BinaryIterator_m_binary == 32
);

extern "C" {
    #[link_name = "_ZN5realm12RuntimeErrorD1Ev"]
    fn runtime_error_d1(this: *mut u8);
    #[link_name = "_ZTIN5realm12RuntimeErrorE"]
    static TI_RUNTIME_ERROR: u8;
}

extern "C-unwind" {
    #[link_name = "_ZNSo5writeEPKcl"]
    fn ostream_write(out: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5clearESt12_Ios_Iostate"]
    fn ios_clear(ios: *mut u8, state: i32);
}

/// A copy of `m_begin` (`BinaryIterator copy = m_begin;`).
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Iter {
    end_of_data: bool,
    col: *const u8,
    ndx: usize,
    pos: usize,
    binary: BinaryData,
}
const _: () = assert!(size_of::<Iter>() == L::BinaryIterator_SIZE);

impl Iter {
    /// `BinaryIterator::get_next() noexcept`. After the last chunk, and for null, the
    /// data is null.
    ///
    /// # Safety
    /// The column must be null or attached, with more than `ndx` elements, and `binary`
    /// null or readable.
    unsafe fn get_next(&mut self) -> BinaryData {
        if self.end_of_data {
            return BinaryData::NULL;
        }
        if self.col.is_null() {
            self.end_of_data = !self.binary.is_null();
            return self.binary;
        }
        // SAFETY: same contract; `pos` is 0 or what the last call left.
        let chunk = unsafe { binary_column_get_at(self.col, self.ndx, &mut self.pos) };
        self.end_of_data = self.pos == 0;
        chunk
    }

    /// The chunks up to the first null one.
    ///
    /// # Safety
    /// As for [`get_next`](Self::get_next). The data must not change during `'a`.
    unsafe fn chunks<'a>(mut self) -> impl Iterator<Item = &'a [u8]> {
        core::iter::from_fn(move || {
            // SAFETY: same contract; a chunk that is not null is readable.
            unsafe {
                let BinaryData { data, size } = self.get_next();
                (!data.is_null()).then(|| core::slice::from_raw_parts(data, size))
            }
        })
    }
}

/// `BinaryIterator ChunkedBinaryData::iterator() const noexcept`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZNK5realm17ChunkedBinaryData8iteratorEv"]
pub unsafe extern "C" fn iterator(ret: *mut Iter, this: &Iter) -> *mut Iter {
    // SAFETY: same contract.
    unsafe { ret.write(*this) };
    ret
}

/// `size_t ChunkedBinaryData::size() const noexcept`
///
/// # Safety
/// The data that `this` refers to must still be there.
#[export_name = "_ZNK5realm17ChunkedBinaryData4sizeEv"]
pub unsafe extern "C" fn size(this: &Iter) -> usize {
    // SAFETY: same contract.
    let chunks = unsafe { this.chunks() };
    chunks.map(<[u8]>::len).take_while(|n| *n != 0).sum()
}

/// `bool ChunkedBinaryData::is_null() const`
///
/// # Safety
/// As for [`size`].
#[export_name = "_ZNK5realm17ChunkedBinaryData7is_nullEv"]
pub unsafe extern "C" fn is_null(this: &Iter) -> bool {
    // SAFETY: same contract.
    unsafe { { *this }.get_next() }.is_null()
}

/// `bool ChunkedBinaryData::empty() const`
///
/// # Safety
/// As for [`size`].
#[export_name = "_ZNK5realm17ChunkedBinaryData5emptyEv"]
pub unsafe extern "C" fn empty(this: &Iter) -> bool {
    // SAFETY: same contract.
    unsafe { { *this }.get_next() }.size == 0
}

/// `char ChunkedBinaryData::operator[](size_t index) const`
///
/// # Safety
/// As for [`size`].
#[export_name = "_ZNK5realm17ChunkedBinaryDataixEm"]
pub unsafe extern "C-unwind" fn index(this: &Iter, mut index: usize) -> u8 {
    // SAFETY: same contract.
    let chunks = unsafe { this.chunks() };
    for chunk in chunks.take_while(|chunk| !chunk.is_empty()) {
        match chunk.get(index) {
            Some(c) => return *c,
            None => index -= chunk.len(),
        }
    }
    let msg = b"Offset is out of range";
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let pe = PendingException::new(L::Exception_SIZE);
        runtime_error_c1(pe.ptr(), L::ErrorCodes_RangeError, msg.len(), msg.as_ptr());
        pe.throw(&raw const TI_RUNTIME_ERROR, runtime_error_d1)
    }
}

type OstringstreamObj = CxxObj<{ L::StdOstringstream_SIZE / 8 }>;

/// `util::hex_dump<char>(data, size, separator, min_digits)` into `ret`.
///
/// # Safety
/// `ret` must be writable for a `std::string`.
unsafe fn hex_dump_chars(ret: *mut u8, data: &[u8], separator: Option<&CStr>, min_digits: i32) {
    let min_digits = if min_digits < 0 { 2 } else { min_digits };
    let mut out = OstringstreamObj::new();
    let os = out.ptr();
    // SAFETY: `out` has room for the stream, which stays in place until it is
    // destroyed.
    unsafe {
        ostringstream_ctor(os); // Throws
        out.constructed(destroy_ostringstream);
        for (k, byte) in data.iter().enumerate() {
            if k != 0 {
                match separator {
                    Some(s) => {
                        ostream_insert(os, s.as_ptr().cast(), s.count_bytes() as isize);
                    }
                    None => {
                        let ios = ios_of(os);
                        let state = *ios.add(L::IosBase_M_streambuf_state).cast::<i32>();
                        ios_clear(ios, state | L::IosState_badbit);
                    }
                }
            }
            set_width(os, i64::from(min_digits));
            set_fill(os, b'0');
            set_flags_field(os, L::IosFmt_basefield, L::IosFmt_hex);
            set_flags_field(os, 0, L::IosFmt_uppercase);
            ostream_insert_long(os, i64::from(*byte)); // Throws
        }
        ostringstream_str(ret, os); // Throws
        release_ostringstream_buf(os);
    }
}

/// `std::string ChunkedBinaryData::hex_dump(const char* separator, int
/// min_digits) const`
///
/// # Safety
/// As for [`size`]. `separator` must be null or a C string, and `ret` writable for a
/// `std::string`.
#[export_name = "_ZNK5realm17ChunkedBinaryData8hex_dumpB5cxx11EPKci"]
pub unsafe extern "C-unwind" fn hex_dump(
    ret: *mut u8,
    this: &Iter,
    separator: *const c_char,
    min_digits: i32,
) -> *mut u8 {
    // `dump` is constructed in the return slot (NRVO); destroy it on unwind.
    struct RetGuard(*mut u8);
    impl Drop for RetGuard {
        fn drop(&mut self) {
            // SAFETY: the string is constructed, and the caller does not see it.
            unsafe { std_string_dispose(self.0) }
        }
    }
    // SAFETY: same contract; the strings are constructed before they are read.
    unsafe {
        let separator = (!separator.is_null()).then(|| CStr::from_ptr(separator));
        std_string_from_bytes(ret, b"");
        let ret_guard = RetGuard(ret);
        for chunk in this.chunks() {
            let mut dump = StdStringObj::new();
            hex_dump_chars(dump.ptr(), chunk, separator, min_digits); // Throws
            dump.constructed(std_string_dispose);
            s_append(ret, s_bytes(dump.ptr())); // Throws
        }
        core::mem::forget(ret_guard);
    }
    ret
}

/// `void ChunkedBinaryData::write_to(util::ResettableExpandableBufferOutputStream&) const`
///
/// # Safety
/// As for [`size`]. `out` must be a constructed stream.
#[export_name = "_ZNK5realm17ChunkedBinaryData8write_toERNS_4util43BasicResettableExpandableBufferOutputStreamIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn write_to(this: &Iter, out: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        for chunk in this.chunks() {
            ostream_write(out, chunk.as_ptr(), chunk.len() as isize); // Throws
        }
    }
}

/// `void ChunkedBinaryData::copy_to(util::AppendBuffer<char>& dest) const`
///
/// # Safety
/// As for [`size`]. The data must not be in `dest`.
#[export_name = "_ZNK5realm17ChunkedBinaryData7copy_toERNS_4util12AppendBufferIcEE"]
pub unsafe extern "C-unwind" fn copy_to(this: &Iter, dest: &mut AppendBuffer) {
    // SAFETY: same contract.
    let (size, chunks) = unsafe { (size(this), this.chunks()) };
    dest.resize(size); // Throws
    let mut out = dest.as_mut_slice();
    for chunk in chunks {
        let (head, tail) = out.split_at_mut(chunk.len());
        head.copy_from_slice(chunk);
        out = tail;
    }
}

/// `BinaryData ChunkedBinaryData::get_first_chunk() const`
#[export_name = "_ZNK5realm17ChunkedBinaryData15get_first_chunkEv"]
pub extern "C" fn get_first_chunk(this: &Iter) -> BinaryData {
    this.binary
}
