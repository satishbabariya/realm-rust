//! Port of `upstream/src/realm/util/load_file.cpp`:
//! `std::string util::load_file(const std::string& path)`.
//!
//! The C++ opens `util::File{path}` (mode_Read), then grows a
//! `util::Buffer<char>` with the inlined `reserve_extra(used, 256)`:
//! `used + 256` (overflow throws `BufferSizeOverflow`), and when that is
//! above the capacity, `max(capacity * 3 / 2, used + 256)` (the product
//! saturating on overflow) as `new char[n]()` (zeroed), the used bytes
//! copied over and the old array `delete[]`d. It reads at `used` until
//! `File::read` returns 0, builds the result string (exact capacity), frees
//! the buffer and closes the file.
//!
//! `BufferSizeOverflow`'s vtable, typeinfo and destructor are weak; the first
//! archive member emitting them is query.o, which is always linked, so they
//! are referenced here.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::char_buffer::Buffer;
use crate::cxx::{CxxObj, PendingException};
use crate::file::{file_d1 as file_dtor, file_read, file_sv_c1 as file_ctor};
use crate::serializer::s_bytes;
use crate::unicode::std_string_from_bytes;

const _: () = assert!(L::UtilFile_SIZE == 48 && L::File_mode_Read == 0);

extern "C" {
    #[link_name = "_ZTVN5realm4util18BufferSizeOverflowE"]
    static BUFFER_SIZE_OVERFLOW_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm4util18BufferSizeOverflowE"]
    static BUFFER_SIZE_OVERFLOW_TI: u8;
    #[link_name = "_ZN5realm4util18BufferSizeOverflowD1Ev"]
    fn buffer_size_overflow_d1(this: *mut u8);
}

#[cold]
fn throw_buffer_size_overflow() -> ! {
    // SAFETY: the exception is one vptr, and the typeinfo and destructor are those of
    // its class.
    unsafe {
        let pe = PendingException::new(8);
        pe.ptr().cast::<*const u8>().write((&raw const BUFFER_SIZE_OVERFLOW_VTABLE).cast::<u8>().wrapping_add(16));
        pe.throw(&raw const BUFFER_SIZE_OVERFLOW_TI, buffer_size_overflow_d1)
    }
}

/// `std::string util::load_file(const std::string& path)`
///
/// # Safety
/// `path` must be a `std::string`, and `ret` writable for one.
#[export_name = "_ZN5realm4util9load_fileERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn load_file(ret: *mut u8, path: *const u8) -> *mut u8 {
    let mut file = CxxObj::<{ L::UtilFile_SIZE / 8 }>::new();
    // SAFETY: `file` has room for the `File`, and stays in place until it is destroyed
    // when this returns or unwinds.
    unsafe {
        let path = s_bytes(path);
        file_ctor(file.ptr(), path.len(), path.as_ptr(), L::File_mode_Read); // Throws
        file.constructed(|p| file_dtor(p));
    }

    let mut buffer = Buffer::new();
    let mut used: usize = 0;
    loop {
        // buffer.reserve_extra(used, 256)
        let Some(min_capacity) = used.checked_add(256) else { throw_buffer_size_overflow() };
        buffer.reserve(used, min_capacity); // Throws
        let free = &mut buffer.as_mut_slice()[used..];
        // SAFETY: the file is open, and `free` is writable.
        let n = unsafe { file_read(file.ptr(), used as i64, free.as_mut_ptr(), free.len()) }; // Throws
        if n == 0 {
            break;
        }
        used += n;
    }
    // SAFETY: the caller provides `ret`.
    unsafe { std_string_from_bytes(ret, &buffer.as_slice()[..used]) }; // Throws
    ret
}
