//! Port of `realm/error_codes.cpp`: the `ErrorCodes::Error` <-> name table,
//! `error_categories`, and the list builders.
//!
//! The switch and the name table are transcribed by
//! `migration/tools/gen_error_codes.py` into `error_codes_tables.rs` (rerun
//! it if upstream changes). The table keeps the C++'s order, which matters:
//! `error_string` returns the first row with a matching code, and
//! `from_string` is `std::lower_bound` with a `strncmp(row, name, size) < 0`
//! predicate followed by an exact `string_view` comparison.
//!
//! The `get_all_*` functions build their `std::vector` with `push_back` /
//! `emplace_back` growth as libstdc++ inlines it: capacity 1, 2, 4, ...
//! (`size + max(size, 1)`), the new buffer from `operator new`, the old one
//! freed with a sized `operator delete`. 160 rows never reach `max_size`, so
//! the `length_error` path is not mirrored.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::mem::size_of;

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::to_string::{ostream_insert, Ostream};
use crate::types::StringView;

/// `struct MapElem { const char* name; ErrorCodes::Error code; }`.
pub(crate) struct MapElem {
    name: &'static CStr,
    code: i32,
}

include!("error_codes_tables.rs");

const _: () = assert!(
    L::StdVector_start == 0 && L::StdVector_finish == 8 && L::StdVector_end_of_storage == 16 && L::StringView_len_then_ptr
);

/// `ErrorCodesMap::operator[](ErrorCodes::Error)`: the first row with this
/// code, or `"unknown"`.
fn name_of(code: i32) -> &'static CStr {
    STRING_TO_ERROR_CODE.iter().find(|e| e.code == code).map_or(c"unknown", |e| e.name)
}

fn view(s: &'static CStr) -> StringView {
    StringView { len: s.count_bytes(), data: s.as_ptr().cast() }
}

/// `strncmp(row, name.data(), name.size()) < 0`: a longer row that starts with `name`
/// is not less.
fn less(row: &CStr, name: &[u8]) -> bool {
    // The NUL of `row` ends the comparison: it is less than any other byte of `name`.
    row.to_bytes_with_nul().iter().zip(name).find(|(a, b)| a != b).is_some_and(|(a, b)| a < b)
}

/// `std::string_view ErrorCodes::error_string(Error)`.
#[export_name = "_ZN5realm10ErrorCodes12error_stringENS0_5ErrorE"]
pub extern "C" fn error_string(code: i32) -> StringView {
    view(name_of(code))
}

/// `ErrorCodes::Error ErrorCodes::from_string(std::string_view)`.
///
/// # Safety
/// `data` must be readable for `len` bytes.
#[export_name = "_ZN5realm10ErrorCodes11from_stringESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C" fn from_string(len: usize, data: *const u8) -> i32 {
    // SAFETY: same contract.
    let name = unsafe { StringView { len, data }.as_bytes() };
    // The table is sorted by name, so this finds what `std::lower_bound` does.
    let row = STRING_TO_ERROR_CODE.partition_point(|e| less(e.name, name));
    match STRING_TO_ERROR_CODE.get(row) {
        Some(e) if e.name.to_bytes() == name => e.code,
        _ => code::UnknownError,
    }
}

const _: () = {
    let mut row = 1;
    while row < STRING_TO_ERROR_CODE.len() {
        let a = STRING_TO_ERROR_CODE[row - 1].name.to_bytes_with_nul();
        let b = STRING_TO_ERROR_CODE[row].name.to_bytes_with_nul();
        let mut i = 0;
        while a[i] == b[i] {
            i += 1; // panics if the names are equal
        }
        assert!(a[i] < b[i], "the table must be sorted");
        row += 1;
    }
};

/// A `std::vector<T>` that grows as with `push_back` / `emplace_back`. It is freed when
/// dropped, which happens while a C++ exception (`bad_alloc`) unwinds.
#[repr(C)]
struct VecBuilder<T: Copy> {
    start: *mut T,
    finish: *mut T,
    end_of_storage: *mut T,
}

impl<T: Copy> VecBuilder<T> {
    fn new() -> Self {
        let null = core::ptr::null_mut();
        VecBuilder { start: null, finish: null, end_of_storage: null }
    }

    fn push(&mut self, value: T) {
        let VecBuilder { start, finish, end_of_storage } = *self;
        // SAFETY: the elements are from `start` to `finish`, in an array that ends at
        // `end_of_storage`. The new array has room for them and for `value`.
        unsafe {
            if finish != end_of_storage {
                finish.write(value);
                self.finish = finish.add(1);
                return;
            }
            let size = (finish.addr() - start.addr()) / size_of::<T>();
            let capacity = size + size.max(1);
            let new_start = operator_new(capacity * size_of::<T>()).cast::<T>(); // Throws
            new_start.add(size).write(value);
            if size > 0 {
                new_start.copy_from_nonoverlapping(start, size);
            }
            self.free();
            self.start = new_start;
            self.finish = new_start.add(size + 1);
            self.end_of_storage = new_start.add(capacity);
        }
    }

    fn free(&mut self) {
        if !self.start.is_null() {
            // SAFETY: the vector owns the array.
            unsafe { operator_delete(self.start.cast(), self.end_of_storage.addr() - self.start.addr()) };
        }
    }

    /// Moves the vector to `ret`.
    ///
    /// # Safety
    /// `ret` must be writable for a `std::vector`.
    unsafe fn finish(self, ret: *mut u8) -> *mut u8 {
        // SAFETY: same contract.
        unsafe { ret.cast::<Self>().write(core::ptr::read(&self)) };
        core::mem::forget(self);
        ret
    }
}

impl<T: Copy> Drop for VecBuilder<T> {
    fn drop(&mut self) {
        self.free();
    }
}

/// A vector with `f` of each row, at `ret`.
///
/// # Safety
/// `ret` must be writable for a `std::vector`.
unsafe fn collect<T: Copy>(ret: *mut u8, f: impl Fn(&MapElem) -> T) -> *mut u8 {
    let mut v = VecBuilder::new();
    for e in &STRING_TO_ERROR_CODE {
        v.push(f(e)); // Throws
    }
    // SAFETY: same contract.
    unsafe { v.finish(ret) }
}

/// `std::vector<ErrorCodes::Error> ErrorCodes::get_all_codes()` (sret).
///
/// # Safety
/// `ret` must be writable for a `std::vector`.
#[export_name = "_ZN5realm10ErrorCodes13get_all_codesEv"]
pub unsafe extern "C-unwind" fn get_all_codes(ret: *mut u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { collect(ret, |e| e.code) } // Throws
}

/// `std::vector<std::string_view> ErrorCodes::get_all_names()` (sret).
///
/// # Safety
/// `ret` must be writable for a `std::vector`.
#[export_name = "_ZN5realm10ErrorCodes13get_all_namesEv"]
pub unsafe extern "C-unwind" fn get_all_names(ret: *mut u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { collect(ret, |e| view(e.name)) } // Throws
}

/// `std::pair<std::string_view, ErrorCodes::Error>` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct NameCode {
    name: StringView,
    code: i32,
    _pad: u32,
}
const _: () = assert!(size_of::<NameCode>() == 24);

/// `std::vector<std::pair<std::string_view, ErrorCodes::Error>>
/// ErrorCodes::get_error_list()` (sret).
///
/// # Safety
/// `ret` must be writable for a `std::vector`.
#[export_name = "_ZN5realm10ErrorCodes14get_error_listEv"]
pub unsafe extern "C-unwind" fn get_error_list(ret: *mut u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { collect(ret, |e| NameCode { name: view(e.name), code: e.code, _pad: 0 }) } // Throws
}

/// `std::ostream& operator<<(std::ostream&, ErrorCodes::Error)`.
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
#[export_name = "_ZN5realmlsERSoNS_10ErrorCodes5ErrorE"]
pub unsafe extern "C-unwind" fn insert_error_code(out: *mut Ostream, code: i32) -> *mut Ostream {
    let s = view(name_of(code));
    // SAFETY: same contract; `s` is static.
    unsafe { ostream_insert(out, s.data, s.len as isize) } // Throws
}
