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

use crate::abi::layout as L;
use crate::cxx::operator_new;
use core::ffi::CStr;

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    fn strlen(s: *const u8) -> usize;
    fn strncmp(a: *const u8, b: *const u8, n: usize) -> i32;
    fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32;
}

extern "C-unwind" {
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    fn ostream_insert(out: *mut u8, s: *const u8, n: isize) -> *mut u8;
}

/// `struct MapElem { const char* name; ErrorCodes::Error code; }`.
pub(crate) struct MapElem {
    name: &'static CStr,
    code: i32,
}

include!("error_codes_tables.rs");

/// `std::string_view` returned in RAX (size) / RDX (data).
#[repr(C)]
pub struct StrView {
    len: usize,
    data: *const u8,
}

const _: () = assert!(
    L::StdVector_start == 0 && L::StdVector_finish == 8 && L::StdVector_end_of_storage == 16 && L::StringView_len_then_ptr
);

/// `ErrorCodesMap::operator[](ErrorCodes::Error)`: the first row with this
/// code, or `"unknown"`.
fn name_of(code: i32) -> &'static CStr {
    for e in STRING_TO_ERROR_CODE.iter() {
        if e.code == code {
            return e.name;
        }
    }
    c"unknown"
}

fn view(s: &'static CStr) -> StrView {
    let p = s.as_ptr() as *const u8;
    StrView { len: unsafe { strlen(p) }, data: p }
}

/// `std::string_view ErrorCodes::error_string(Error)`.
#[export_name = "_ZN5realm10ErrorCodes12error_stringENS0_5ErrorE"]
pub extern "C" fn error_string(code: i32) -> StrView {
    view(name_of(code))
}

/// `ErrorCodes::Error ErrorCodes::from_string(std::string_view)`.
#[export_name = "_ZN5realm10ErrorCodes11from_stringESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C" fn from_string(len: usize, data: *const u8) -> i32 {
    // std::lower_bound(begin, end, name, strncmp(row.name, name.data(), name.size()) < 0)
    let table = &STRING_TO_ERROR_CODE;
    let mut first = 0usize;
    let mut count = table.len() as isize;
    while count > 0 {
        let half = count >> 1;
        let mid = first + half as usize;
        if strncmp(table[mid].name.as_ptr().cast(), data, len) < 0 {
            first = mid + 1;
            count -= half + 1;
        } else {
            count = half;
        }
    }
    // it != end && it->name == name
    if first != table.len() {
        let name = table[first].name.as_ptr() as *const u8;
        if strlen(name) == len && (len == 0 || memcmp(data, name, len) == 0) {
            return table[first].code;
        }
    }
    code::UnknownError
}

/// `std::vector<T>` (begin, end, end of storage) built in place at `v`.
struct VecBuilder {
    v: *mut *mut u8,
    elem: usize,
}

impl VecBuilder {
    unsafe fn new(v: *mut u8, elem: usize) -> Self {
        let v = v as *mut *mut u8;
        *v = core::ptr::null_mut();
        *v.add(1) = core::ptr::null_mut();
        *v.add(2) = core::ptr::null_mut();
        VecBuilder { v, elem }
    }

    /// `push_back` / `emplace_back` of the `elem` bytes at `src`.
    unsafe fn push(&mut self, src: *const u8) {
        let v = self.v;
        let (start, finish, eos) = (*v, *v.add(1), *v.add(2));
        if finish != eos {
            core::ptr::copy_nonoverlapping(src, finish, self.elem);
            *v.add(1) = finish.add(self.elem);
            return;
        }
        let size = (finish as usize - start as usize) / self.elem;
        let cap = size + core::cmp::max(size, 1);
        let new_start = operator_new(cap * self.elem);
        let used = size * self.elem;
        core::ptr::copy_nonoverlapping(src, new_start.add(used), self.elem);
        if used > 0 {
            core::ptr::copy(start, new_start, used);
        }
        if !start.is_null() {
            operator_delete(start, eos as usize - start as usize);
        }
        *v = new_start;
        *v.add(1) = new_start.add(used + self.elem);
        *v.add(2) = new_start.add(cap * self.elem);
    }
}

impl Drop for VecBuilder {
    /// Only reached while a C++ exception (`bad_alloc`) unwinds: the
    /// partly built vector is destroyed.
    fn drop(&mut self) {
        unsafe {
            let start = *self.v;
            if !start.is_null() {
                operator_delete(start, *self.v.add(2) as usize - start as usize);
            }
        }
    }
}

/// `std::vector<ErrorCodes::Error> ErrorCodes::get_all_codes()` (sret).
#[export_name = "_ZN5realm10ErrorCodes13get_all_codesEv"]
pub unsafe extern "C-unwind" fn get_all_codes(ret: *mut u8) -> *mut u8 {
    let mut b = VecBuilder::new(ret, 4);
    for e in STRING_TO_ERROR_CODE.iter() {
        b.push((&raw const e.code).cast());
    }
    core::mem::forget(b);
    ret
}

/// `std::vector<std::string_view> ErrorCodes::get_all_names()` (sret).
#[export_name = "_ZN5realm10ErrorCodes13get_all_namesEv"]
pub unsafe extern "C-unwind" fn get_all_names(ret: *mut u8) -> *mut u8 {
    let mut b = VecBuilder::new(ret, 16);
    for e in STRING_TO_ERROR_CODE.iter() {
        let sv = view(e.name);
        b.push((&raw const sv).cast());
    }
    core::mem::forget(b);
    ret
}

/// `std::pair<std::string_view, ErrorCodes::Error>` (24 bytes).
#[repr(C)]
struct NameCode {
    name: StrView,
    code: i32,
    _pad: u32,
}

/// `std::vector<std::pair<std::string_view, ErrorCodes::Error>>
/// ErrorCodes::get_error_list()` (sret).
#[export_name = "_ZN5realm10ErrorCodes14get_error_listEv"]
pub unsafe extern "C-unwind" fn get_error_list(ret: *mut u8) -> *mut u8 {
    const _: () = assert!(core::mem::size_of::<NameCode>() == 24);
    let mut b = VecBuilder::new(ret, 24);
    for e in STRING_TO_ERROR_CODE.iter() {
        let p = NameCode { name: view(e.name), code: e.code, _pad: 0 };
        b.push((&raw const p).cast());
    }
    core::mem::forget(b);
    ret
}

/// `std::ostream& operator<<(std::ostream&, ErrorCodes::Error)`.
#[export_name = "_ZN5realmlsERSoNS_10ErrorCodes5ErrorE"]
pub unsafe extern "C-unwind" fn insert_error_code(out: *mut u8, code: i32) -> *mut u8 {
    let s = view(name_of(code));
    ostream_insert(out, s.data, s.len as isize)
}
