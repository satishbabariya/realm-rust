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

use crate::abi::layout as L;

extern "C-unwind" {
    /// `std::basic_ostream<char>& std::basic_ostream<char>::write(const char*, std::streamsize)`
    #[link_name = "_ZNSo5writeEPKcl"]
    fn ostream_write(this: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[link_name = "__cxa_throw"]
    fn cxa_throw(obj: *mut u8, tinfo: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> !;
    #[link_name = "_ZNSt14overflow_errorC1EPKc"]
    fn overflow_error_ctor(this: *mut u8, what: *const u8);
}
extern "C" {
    #[link_name = "__cxa_allocate_exception"]
    fn cxa_allocate_exception(size: usize) -> *mut u8;
    #[link_name = "_ZTISt14overflow_error"]
    static TYPEINFO_OVERFLOW_ERROR: u8;
    #[link_name = "_ZNSt14overflow_errorD1Ev"]
    fn overflow_error_dtor(this: *mut u8);
}

#[inline(always)]
unsafe fn next_ref(this: *mut u8) -> *mut usize {
    this.add(L::OutputStream_m_next_ref) as *mut usize
}

#[inline(always)]
unsafe fn out(this: *mut u8) -> *mut u8 {
    *(this.add(L::OutputStream_m_out) as *const *mut u8)
}

/// `throw util::overflow_error("Stream size overflow")` (see module doc).
#[cold]
unsafe fn throw_stream_size_overflow() -> ! {
    let e = cxa_allocate_exception(L::std_overflow_error_SIZE);
    overflow_error_ctor(e, c"Stream size overflow".as_ptr().cast());
    cxa_throw(e, &raw const TYPEINFO_OVERFLOW_ERROR, overflow_error_dtor);
}

/// `m_next_ref += size` with `int_add_with_overflow_detect`.
#[inline(always)]
unsafe fn advance(this: *mut u8, size: usize) {
    match (*next_ref(this)).checked_add(size) {
        Some(v) => *next_ref(this) = v,
        None => throw_stream_size_overflow(),
    }
}

/// `void OutputStream::do_write(const char* data, size_t size)`
#[export_name = "_ZN5realm5_impl12OutputStream8do_writeEPKcm"]
pub unsafe extern "C-unwind" fn do_write(this: *mut u8, data: *const u8, size: usize) {
    let mut data_1 = data;
    let mut size_1 = size;
    // Handle the case where 'size_t' has a larger range than 'std::streamsize'.
    let max_streamsize = isize::MAX;
    let mut max_put = usize::MAX;
    if (max_streamsize as u128) < (max_put as u128) {
        max_put = max_streamsize as usize;
    }
    while max_put < size_1 {
        ostream_write(out(this), data_1, max_put as isize);
        data_1 = data_1.add(max_put);
        size_1 -= max_put;
    }
    ostream_write(out(this), data_1, size_1 as isize);
}

/// `void OutputStream::write(const char* data, size_t size)`
#[export_name = "_ZN5realm5_impl12OutputStream5writeEPKcm"]
pub unsafe extern "C-unwind" fn write(this: *mut u8, data: *const u8, size: usize) {
    do_write(this, data, size);
    advance(this, size);
}

/// `ref_type OutputStream::write_array(const char* data, size_t size, uint32_t checksum)`
/// (virtual, `ArrayWriterBase::write_array`). The checksum is written in place
/// of the first 4 bytes of `data`, which is the node header's checksum word.
#[export_name = "_ZN5realm5_impl12OutputStream11write_arrayEPKcmj"]
pub unsafe extern "C-unwind" fn write_array(this: *mut u8, data: *const u8, size: usize, checksum: u32) -> usize {
    let cksum_bytes = checksum.to_ne_bytes();
    ostream_write(out(this), cksum_bytes.as_ptr(), 4);
    do_write(this, data.add(4), size.wrapping_sub(4));
    let r = *next_ref(this);
    advance(this, size);
    r
}
