//! `util::File::Streambuf` (`realm/util/file.hpp`): a `std::streambuf` that writes to a file.
//!
//! Its members are inline in C++. Its vtable is weak and first emitted by an object that is always
//! linked, so it is referenced, not defined, here.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;

use crate::abi::layout as L;
use crate::cxx::{operator_new_array, try_catch_all, OnUnwind};
use crate::file::{file_write, get_file_pos, seek, File};
use crate::memory_output_stream::Streambuf;

extern "C" {
    #[link_name = "_ZTVN5realm4util4File9StreambufE"]
    static VTABLE: [*const u8; 0];
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
}

/// `File::Streambuf`. It must stay in place, because a stream points to it.
#[repr(C)]
pub(crate) struct FileStreambuf {
    base: Streambuf,
    file: *const File,
    buffer: *mut u8,
}

const _: () = {
    assert!(size_of::<FileStreambuf>() == L::FileStreambuf_SIZE);
    assert!(offset_of!(FileStreambuf, file) == L::FileStreambuf_m_file);
    assert!(offset_of!(FileStreambuf, buffer) == L::FileStreambuf_m_buffer);
};

impl FileStreambuf {
    /// `Streambuf(file, buffer_size)`
    ///
    /// # Safety
    /// `this` must be writable, and the file exist as long as this.
    pub(crate) unsafe fn construct(this: *mut Self, file: *const File, buffer_size: usize) {
        // SAFETY: same contract.
        unsafe {
            let base = &raw mut (*this).base;
            Streambuf::construct(base);
            let on_unwind = OnUnwind::new(base, Streambuf::destroy);
            (*base).vptr = vptr();
            (&raw mut (*this).file).write(file);
            let buffer = operator_new_array(buffer_size); // Throws
            on_unwind.disarm();
            (&raw mut (*this).buffer).write(buffer);
            (*base).pbase = buffer;
            (*base).pptr = buffer;
            (*base).epptr = buffer.add(buffer_size);
        }
    }

    /// `~Streambuf()`: writes what is left, and ignores errors.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (*this).base.vptr = vptr();
            if (*(*this).file).is_attached() {
                try_catch_all(|| (*this).flush());
            }
            if !(*this).buffer.is_null() {
                operator_delete_array((*this).buffer);
            }
            Streambuf::destroy(&raw mut (*this).base);
        }
    }

    /// `flush()`: writes the buffer to the file.
    pub(crate) fn flush(&mut self) {
        let (begin, len) = (self.base.pbase, self.base.pptr.addr() - self.base.pbase.addr());
        if len == 0 {
            return;
        }
        // SAFETY: the file exists as long as this, and the bytes are written.
        unsafe {
            let file = &*self.file;
            let pos = get_file_pos(file); // Throws
            file_write(file, pos, begin, len); // Throws
            self.base.pbase = self.buffer;
            self.base.pptr = self.buffer;
            seek(file, pos + len as i64); // Throws
        }
    }
}

fn vptr() -> *const u8 {
    (&raw const VTABLE).cast::<u8>().wrapping_add(16)
}
