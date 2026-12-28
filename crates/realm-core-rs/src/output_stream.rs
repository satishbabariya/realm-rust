//! Port of `realm/impl/output_stream.cpp`: `_impl::OutputStream`, the
//! `ArrayWriterBase` that `Group::write` streams a whole realm through.
//! Compaction (`DB::compact`) writes every node of every trace's final file
//! through `write_array`. This is format-critical: the 4-byte checksum replaces
//! the first header word, and the returned refs are the byte offsets that
//! parents store.
//!
//! Layout (probe): `{ vptr, ref_type m_next_ref, std::ostream& m_out }`.
//! The vtable, typeinfo and the inline destructors are emitted in every object
//! that includes the header, so this unit defines only the three out-of-line
//! members.
//!
//! Deviation, on an untraceable error path: the C++ throws
//! `util::overflow_error` (`ExceptionWithBacktrace<std::overflow_error>`) when
//! `m_next_ref` would overflow. This throws its base `std::overflow_error`
//! instead, which every catch site in realm-core also matches; none names the
//! derived type. An ostream exception unwinding through these frames aborts,
//! because the crate is built with `panic=abort`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;

use crate::abi::layout as L;

extern "C-unwind" {
    /// `std::basic_ostream<char>& std::basic_ostream<char>::write(const char*, std::streamsize)`
    #[link_name = "_ZNSo5writeEPKcl"]
    fn ostream_write(this: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[link_name = "_ZNSt14overflow_errorC1EPKc"]
    fn overflow_error_ctor(this: *mut u8, what: *const u8);
}
extern "C" {
    #[link_name = "_ZTVN5realm5_impl12OutputStreamE"]
    static VTABLE: [*const u8; 0];
    #[link_name = "_ZTISt14overflow_error"]
    static TYPEINFO_OVERFLOW_ERROR: u8;
    #[link_name = "_ZNSt14overflow_errorD1Ev"]
    fn overflow_error_dtor(this: *mut u8);
}

/// A C++ `OutputStream`, which writes to a `std::ostream`. A reference to one is a promise that this
/// is still there.
#[repr(C)]
pub struct OutputStream {
    vptr: *const u8,
    next_ref: usize,
    out: *mut u8,
}
const _: () = assert!(size_of::<OutputStream>() == L::OutputStream_SIZE);
const _: () = assert!(offset_of!(OutputStream, next_ref) == L::OutputStream_m_next_ref);
const _: () = assert!(offset_of!(OutputStream, out) == L::OutputStream_m_out);

/// `throw util::overflow_error("Stream size overflow")` (see module doc).
#[cold]
fn throw_stream_size_overflow() -> ! {
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let pe = crate::cxx::PendingException::new(L::std_overflow_error_SIZE);
        overflow_error_ctor(pe.ptr(), c"Stream size overflow".as_ptr().cast());
        pe.throw(&raw const TYPEINFO_OVERFLOW_ERROR, overflow_error_dtor)
    }
}

impl OutputStream {
    /// `OutputStream(out)`
    ///
    /// # Safety
    /// `out` must be a constructed `std::ostream`, which outlives this.
    pub(crate) unsafe fn new(out: *mut u8) -> Self {
        // The functions are after the offset to top and the type info.
        let vptr = (&raw const VTABLE).cast::<u8>().wrapping_add(16);
        OutputStream { vptr, next_ref: 0, out }
    }

    /// `write(data, size)`
    pub(crate) fn write(&mut self, bytes: &[u8]) {
        // SAFETY: the stream is constructed.
        unsafe { write((&raw mut *self).cast(), bytes.as_ptr(), bytes.len()) } // Throws
    }

    /// `get_ref_of_next_array()`
    pub(crate) fn next_ref(&self) -> usize {
        self.next_ref
    }

    /// `m_next_ref += size` with `int_add_with_overflow_detect`. Returns the old value.
    fn advance(&mut self, size: usize) -> usize {
        match self.next_ref.checked_add(size) {
            Some(next_ref) => core::mem::replace(&mut self.next_ref, next_ref),
            None => throw_stream_size_overflow(),
        }
    }
}

/// `void OutputStream::do_write(const char* data, size_t size)`
///
/// # Safety
/// `this` must be a constructed `OutputStream` whose `std::ostream` is still there.
/// `data` must be readable for `size` bytes.
#[export_name = "_ZN5realm5_impl12OutputStream8do_writeEPKcm"]
pub unsafe extern "C-unwind" fn do_write(this: *mut u8, mut data: *const u8, mut size: usize) {
    // `std::streamsize` is signed, so a larger size takes more than one write.
    const MAX_PUT: usize = isize::MAX as usize;
    // SAFETY: same contract; the writes go through `data` once.
    unsafe {
        let out = (*this.cast::<OutputStream>()).out;
        while size > MAX_PUT {
            ostream_write(out, data, MAX_PUT as isize); // Throws
            data = data.add(MAX_PUT);
            size -= MAX_PUT;
        }
        ostream_write(out, data, size as isize); // Throws
    }
}

/// `void OutputStream::write(const char* data, size_t size)`
///
/// # Safety
/// `this` must be a constructed `OutputStream` whose `std::ostream` is still there.
/// `data` must be readable for `size` bytes.
#[export_name = "_ZN5realm5_impl12OutputStream5writeEPKcm"]
pub unsafe extern "C-unwind" fn write(this: *mut u8, data: *const u8, size: usize) {
    // SAFETY: same contract.
    unsafe {
        do_write(this, data, size); // Throws
        (*this.cast::<OutputStream>()).advance(size); // Throws
    }
}

/// `ref_type OutputStream::write_array(const char* data, size_t size, uint32_t checksum)`
/// (virtual, `ArrayWriterBase::write_array`). The checksum is written in place
/// of the first 4 bytes of `data`, which is the node header's checksum word.
///
/// # Safety
/// `this` must be a constructed `OutputStream` whose `std::ostream` is still there.
/// `data` must be readable for `size` bytes.
/// `size` must be at least 4.
#[export_name = "_ZN5realm5_impl12OutputStream11write_arrayEPKcmj"]
pub unsafe extern "C-unwind" fn write_array(this: *mut u8, data: *const u8, size: usize, checksum: u32) -> usize {
    // SAFETY: same contract.
    unsafe {
        ostream_write((*this.cast::<OutputStream>()).out, checksum.to_ne_bytes().as_ptr(), 4); // Throws
        do_write(this, data.add(4), size - 4); // Throws
        (*this.cast::<OutputStream>()).advance(size) // Throws
    }
}
