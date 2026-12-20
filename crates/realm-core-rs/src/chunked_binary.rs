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

use crate::abi::layout as L;
use crate::column_binary::BinaryData;
use crate::cxx::{operator_new_array, CxxObj, PendingException, StdStringObj};
use crate::global_key::{set_fill, set_flags_field, set_width};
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
        && L::AppendBufferChar_m_buffer == 0
        && L::UtilBufferChar_m_data == 0
        && L::UtilBufferChar_m_size == 8
        && L::AppendBufferChar_m_size == 16
);

extern "C" {
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
    #[link_name = "_ZN5realm12RuntimeErrorD1Ev"]
    fn runtime_error_d1(this: *mut u8);
    #[link_name = "_ZTIN5realm12RuntimeErrorE"]
    static TI_RUNTIME_ERROR: u8;
}

extern "C-unwind" {
    #[link_name = "_ZN5realm12RuntimeErrorC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn runtime_error_c1(this: *mut u8, code: i32, len: usize, data: *const u8);
    #[link_name = "_ZNSo5writeEPKcl"]
    fn ostream_write(out: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5clearESt12_Ios_Iostate"]
    fn ios_clear(ios: *mut u8, state: i32);
}

/// A copy of `m_begin` (`BinaryIterator copy = m_begin;`).
#[derive(Clone, Copy)]
#[repr(C)]
struct Iter {
    end_of_data: bool,
    col: *const u8,
    ndx: usize,
    pos: usize,
    binary: BinaryData,
}
const _: () = assert!(core::mem::size_of::<Iter>() == L::BinaryIterator_SIZE);

impl Iter {
    unsafe fn of(this: *const u8) -> Iter {
        *(this as *const Iter)
    }

    /// `BinaryIterator::get_next() noexcept`
    unsafe fn get_next(&mut self) -> BinaryData {
        if !self.end_of_data {
            if !self.col.is_null() {
                let ret = crate::column_binary::binary_column_get_at(self.col, self.ndx, &mut self.pos);
                self.end_of_data = self.pos == 0;
                return ret;
            } else if !self.binary.data.is_null() {
                self.end_of_data = true;
                return self.binary;
            }
        }
        BinaryData { data: core::ptr::null(), size: 0 }
    }
}

/// `BinaryIterator ChunkedBinaryData::iterator() const noexcept`
#[export_name = "_ZNK5realm17ChunkedBinaryData8iteratorEv"]
pub unsafe extern "C" fn iterator(ret: *mut u8, this: *const u8) -> *mut u8 {
    *(ret as *mut Iter) = Iter::of(this);
    ret
}

/// `size_t ChunkedBinaryData::size() const noexcept`
#[export_name = "_ZNK5realm17ChunkedBinaryData4sizeEv"]
pub unsafe extern "C" fn size(this: *const u8) -> usize {
    let mut copy = Iter::of(this);
    let mut result = 0usize;
    loop {
        let chunk = copy.get_next();
        result = result.wrapping_add(chunk.size);
        if chunk.size == 0 {
            break;
        }
    }
    result
}

/// `bool ChunkedBinaryData::is_null() const`
#[export_name = "_ZNK5realm17ChunkedBinaryData7is_nullEv"]
pub unsafe extern "C" fn is_null(this: *const u8) -> bool {
    let mut copy = Iter::of(this);
    copy.get_next().data.is_null()
}

/// `bool ChunkedBinaryData::empty() const`
#[export_name = "_ZNK5realm17ChunkedBinaryData5emptyEv"]
pub unsafe extern "C" fn empty(this: *const u8) -> bool {
    let mut copy = Iter::of(this);
    copy.get_next().size == 0
}

/// `char ChunkedBinaryData::operator[](size_t index) const`
#[export_name = "_ZNK5realm17ChunkedBinaryDataixEm"]
pub unsafe extern "C-unwind" fn index(this: *const u8, index: usize) -> u8 {
    let mut copy = Iter::of(this);
    let mut i = index;
    loop {
        let chunk = copy.get_next();
        if chunk.size > i {
            return *chunk.data.add(i);
        }
        i = i.wrapping_sub(chunk.size);
        if chunk.size == 0 {
            break;
        }
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let msg = b"Offset is out of range";
    runtime_error_c1(pe.ptr(), L::ErrorCodes_RangeError, msg.len(), msg.as_ptr());
    pe.throw(&raw const TI_RUNTIME_ERROR, runtime_error_d1)
}

type OstringstreamObj = CxxObj<{ L::StdOstringstream_SIZE / 8 }>;

/// `util::hex_dump<char>(data, size, separator, min_digits)` into `ret`.
unsafe fn hex_dump_chars(ret: *mut u8, data: *const u8, size: usize, separator: *const u8, min_digits: i32) {
    let min_digits = if min_digits < 0 { 2 } else { min_digits };
    let mut out = OstringstreamObj::new();
    ostringstream_ctor(out.ptr());
    out.constructed(destroy_ostringstream);
    let os = out.ptr();
    for k in 0..size {
        if k != 0 {
            if separator.is_null() {
                let ios = crate::global_key::ios_of(os);
                let state = *(ios.add(L::IosBase_M_streambuf_state) as *const i32);
                ios_clear(ios, state | L::IosState_badbit);
            } else {
                let n = core::ffi::CStr::from_ptr(separator.cast()).to_bytes().len();
                ostream_insert(os, separator, n as isize);
            }
        }
        set_width(os, min_digits as i64);
        set_fill(os, b'0');
        set_flags_field(os, L::IosFmt_basefield, L::IosFmt_hex);
        set_flags_field(os, 0, L::IosFmt_uppercase);
        ostream_insert_long(os, *data.add(k) as i64);
    }
    ostringstream_str(ret, os);
    release_ostringstream_buf(os);
    out.destroy();
}

/// `std::string ChunkedBinaryData::hex_dump(const char* separator, int
/// min_digits) const`
#[export_name = "_ZNK5realm17ChunkedBinaryData8hex_dumpB5cxx11EPKci"]
pub unsafe extern "C-unwind" fn hex_dump(ret: *mut u8, this: *const u8, separator: *const u8, min_digits: i32) -> *mut u8 {
    let mut copy = Iter::of(this);
    std_string_from_bytes(ret, b"");
    let mut guard = StdStringObj::new();
    // `dump` is constructed in the return slot (NRVO); destroy it on unwind.
    struct RetGuard(*mut u8);
    impl Drop for RetGuard {
        fn drop(&mut self) {
            unsafe { std_string_dispose(self.0) }
        }
    }
    let ret_guard = RetGuard(ret);
    loop {
        let chunk = copy.get_next();
        if chunk.data.is_null() {
            break;
        }
        hex_dump_chars(guard.ptr(), chunk.data, chunk.size, separator, min_digits);
        guard.constructed(std_string_dispose);
        crate::serializer::s_append(ret, crate::serializer::s_bytes(guard.ptr()));
        guard.destroy();
    }
    core::mem::forget(ret_guard);
    ret
}

/// `void ChunkedBinaryData::write_to(util::ResettableExpandableBufferOutputStream&) const`
#[export_name = "_ZNK5realm17ChunkedBinaryData8write_toERNS_4util43BasicResettableExpandableBufferOutputStreamIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn write_to(this: *const u8, out: *mut u8) {
    let mut copy = Iter::of(this);
    loop {
        let chunk = copy.get_next();
        if chunk.data.is_null() {
            break;
        }
        ostream_write(out, chunk.data, chunk.size as isize);
    }
}

/// `void ChunkedBinaryData::copy_to(util::AppendBuffer<char>& dest) const`
#[export_name = "_ZNK5realm17ChunkedBinaryData7copy_toERNS_4util12AppendBufferIcEE"]
pub unsafe extern "C-unwind" fn copy_to(this: *const u8, dest: *mut u8) {
    let sz = size(this);
    // dest.resize(sz): m_buffer.reserve(m_size, sz); m_size = sz.
    let data_slot = dest.add(L::AppendBufferChar_m_buffer + L::UtilBufferChar_m_data) as *mut *mut u8;
    let cap_slot = dest.add(L::AppendBufferChar_m_buffer + L::UtilBufferChar_m_size) as *mut usize;
    let size_slot = dest.add(L::AppendBufferChar_m_size) as *mut usize;
    let used = *size_slot;
    let capacity = *cap_slot;
    if capacity < sz {
        let mut new_capacity = capacity.checked_mul(3).unwrap_or(usize::MAX) / 2;
        if new_capacity < sz {
            new_capacity = sz;
        }
        let new_data = operator_new_array(new_capacity);
        core::ptr::write_bytes(new_data, 0, new_capacity);
        if used != 0 {
            core::ptr::copy(*data_slot, new_data, used);
        }
        let old = core::mem::replace(&mut *data_slot, new_data);
        if !old.is_null() {
            operator_delete_array(old);
        }
        *cap_slot = new_capacity;
    }
    *size_slot = sz;
    // util::Span out(dest); copy each chunk, then out = out.sub_span(n).
    let mut out = *data_slot;
    let mut copy = Iter::of(this);
    loop {
        let chunk = copy.get_next();
        if chunk.data.is_null() {
            break;
        }
        if chunk.size != 0 {
            core::ptr::copy(chunk.data, out, chunk.size);
        }
        out = out.add(chunk.size);
    }
}

/// `BinaryData ChunkedBinaryData::get_first_chunk() const`
#[export_name = "_ZNK5realm17ChunkedBinaryData15get_first_chunkEv"]
pub unsafe extern "C" fn get_first_chunk(this: *const u8) -> BinaryData {
    Iter::of(this).binary
}
