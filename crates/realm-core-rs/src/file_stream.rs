//! `util::File::Streambuf` (`realm/util/file.hpp`): a `std::streambuf` that writes to a file.
//!
//! A `std::ostream` calls it through the table of virtual functions here.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;
use core::ptr::null;

use crate::abi::layout as L;
use crate::abi::vtable::{address_point, Slot};
use crate::cxx::{operator_new_array, try_catch_all, OnUnwind};
use crate::file::{file_write, get_file_pos, seek, File};
use crate::memory_output_stream::Streambuf;

extern "C" {
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
}

/// The functions that `std::basic_streambuf<char>` has for what this does not do.
mod base {
    macro_rules! functions {
        ($($name:ident = $symbol:literal)*) => {
            extern "C-unwind" {
                $(#[link_name = concat!("_ZNSt15basic_streambufIcSt11char_traitsIcEE", $symbol)]
                pub(super) fn $name();)*
            }
        };
    }
    functions! {
        imbue = "5imbueERKSt6locale"
        setbuf = "6setbufEPcl"
        seekoff = "7seekoffElSt12_Ios_SeekdirSt13_Ios_Openmode"
        seekpos = "7seekposESt4fposI11__mbstate_tESt13_Ios_Openmode"
        showmanyc = "9showmanycEv"
        xsgetn = "6xsgetnEPcl"
        underflow = "9underflowEv"
        uflow = "5uflowEv"
        pbackfail = "9pbackfailEi"
        xsputn = "6xsputnEPKcl"
    }
}

/// The table of virtual functions. Nothing deletes a buffer through it and nothing seeks in one, so there are no
/// destructors, and `seekpos` is the one that fails.
static VTABLE: [Slot; 16] = [
    Slot::new(null()), // the offset to the top
    Slot::new(null()), // the type
    Slot::new(null()), // ~Streambuf()
    Slot::new(null()), // ~Streambuf(), deleting
    Slot::new(base::imbue as *const u8),
    Slot::new(base::setbuf as *const u8),
    Slot::new(base::seekoff as *const u8),
    Slot::new(base::seekpos as *const u8),
    Slot::new(sync as *const u8),
    Slot::new(base::showmanyc as *const u8),
    Slot::new(base::xsgetn as *const u8),
    Slot::new(base::underflow as *const u8),
    Slot::new(base::uflow as *const u8),
    Slot::new(base::pbackfail as *const u8),
    Slot::new(base::xsputn as *const u8),
    Slot::new(overflow as *const u8),
];

/// `sync()`: `std::ostream::flush` calls this.
extern "C-unwind" fn sync(this: &mut FileStreambuf) -> i32 {
    this.flush(); // Throws
    0
}

/// `overflow(c)`: writes the full buffer to the file, and then puts `c` in it.
extern "C-unwind" fn overflow(this: &mut FileStreambuf, c: i32) -> i32 {
    const EOF: i32 = -1;
    this.flush(); // Throws
    if c == EOF {
        return 0; // anything but EOF
    }
    // SAFETY: the buffer is empty now, and has room for at least one byte.
    unsafe {
        this.base.pptr.write(c as u8);
        this.base.pptr = this.base.pptr.add(1);
    }
    c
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
            (*base).vptr = address_point(&VTABLE);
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
            (*this).base.vptr = address_point(&VTABLE);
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
