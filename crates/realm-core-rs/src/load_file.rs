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

use crate::abi::layout as L;
use crate::cxx::{operator_new_array, CxxObj, PendingException};
use crate::unicode::std_string_from_bytes;

const _: () = assert!(L::UtilFile_SIZE == 48 && L::UtilBufferChar_SIZE == 16 && L::File_mode_Read == 0);

extern "C" {
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
    #[link_name = "_ZTVN5realm4util18BufferSizeOverflowE"]
    static BUFFER_SIZE_OVERFLOW_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm4util18BufferSizeOverflowE"]
    static BUFFER_SIZE_OVERFLOW_TI: u8;
    #[link_name = "_ZN5realm4util18BufferSizeOverflowD1Ev"]
    fn buffer_size_overflow_d1(this: *mut u8);
}

extern "C-unwind" {
    #[link_name = "_ZN5realm4util4FileC1ESt17basic_string_viewIcSt11char_traitsIcEENS1_4ModeE"]
    fn file_ctor(this: *mut u8, len: usize, data: *const u8, mode: i32);
    #[link_name = "_ZN5realm4util4File4readElPcm"]
    fn file_read(this: *mut u8, pos: i64, data: *mut u8, size: usize) -> usize;
    #[link_name = "_ZN5realm4util4FileD1Ev"]
    fn file_dtor(this: *mut u8);
}

unsafe fn file_destroy(p: *mut u8) {
    file_dtor(p)
}

/// `util::Buffer<char>`'s `unique_ptr<char[]>` (deleted on unwind).
struct CharArray(*mut u8);
impl Drop for CharArray {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { operator_delete_array(self.0) }
        }
    }
}

#[cold]
unsafe fn throw_buffer_size_overflow() -> ! {
    let pe = PendingException::new(8);
    *(pe.ptr() as *mut *const u8) = (BUFFER_SIZE_OVERFLOW_VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(&raw const BUFFER_SIZE_OVERFLOW_TI, buffer_size_overflow_d1)
}

/// `std::string util::load_file(const std::string& path)`
#[export_name = "_ZN5realm4util9load_fileERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn load_file(ret: *mut u8, path: *const u8) -> *mut u8 {
    let mut file = CxxObj::<{ L::UtilFile_SIZE / 8 }>::new();
    let len = *(path.add(L::StdString_len) as *const usize);
    let data = *(path.add(L::StdString_ptr) as *const *const u8);
    file_ctor(file.ptr(), len, data, L::File_mode_Read);
    file.constructed(file_destroy);

    let mut buffer = CharArray(core::ptr::null_mut());
    let mut capacity = 0usize;
    let mut used = 0usize;
    loop {
        // buffer.reserve_extra(used_size, 256)
        let min_capacity = match used.checked_add(256) {
            Some(v) => v,
            None => throw_buffer_size_overflow(),
        };
        if capacity < min_capacity {
            let mut new_capacity = capacity.checked_mul(3).unwrap_or(usize::MAX) / 2;
            if new_capacity < min_capacity {
                new_capacity = min_capacity;
            }
            let new_data = operator_new_array(new_capacity);
            core::ptr::write_bytes(new_data, 0, new_capacity);
            if used != 0 {
                core::ptr::copy(buffer.0, new_data, used);
            }
            let old = core::mem::replace(&mut buffer.0, new_data);
            capacity = new_capacity;
            if !old.is_null() {
                operator_delete_array(old);
            }
        }
        let n = file_read(file.ptr(), used as i64, buffer.0.add(used), capacity - used);
        if n == 0 {
            break;
        }
        used += n;
    }
    let bytes: &[u8] = if used == 0 { &[] } else { core::slice::from_raw_parts(buffer.0, used) };
    std_string_from_bytes(ret, bytes);
    drop(buffer);
    file.destroy();
    ret
}
