//! Port of `upstream/src/realm/util/platform_info.cpp` (the non-Windows
//! branch): `util::get_platform_info(PlatformInfo&)`.
//!
//! Heap fidelity, as in the oracle object:
//! - `info_3.x = cstr` assigns into an empty (SSO, capacity 15) string: up to
//!   15 bytes stay local; longer values go through `_M_create(len, 15)`, so
//!   the capacity is `max(len, 30)`.
//! - `info = std::move(info_3)` is the implicit member-wise move assignment
//!   (libstdc++ `basic_string::operator=(&&)`): a local source is copied into
//!   the destination's buffer; a heap source is stolen and the destination's
//!   old heap buffer (if any) is handed back to the source.
//! - `info_3` is then destroyed member by member in reverse order.
//! - `uname` failure throws `std::system_error(make_basic_system_error_code(errno))`:
//!   `runtime_error(ec.message())`, then the code.

#![allow(clashing_extern_declarations)]

use crate::abi::layout as L;
use crate::cxx::{operator_new, PendingException};
use crate::unicode::std_string_dispose;

const S: usize = L::StdString_SIZE;
const FIELDS: usize = 5;
/// `struct utsname`: six 65-byte fields on Linux/glibc.
const UTS_LEN: usize = 65;

#[repr(C)]
struct ErrorCode {
    value: i32,
    cat: *const *const usize,
}

extern "C" {
    fn uname(buf: *mut u8) -> i32;
    fn strlen(s: *const u8) -> usize;
    fn __errno_location() -> *mut i32;
    #[link_name = "_ZN5realm4util5error15make_error_codeENS1_19basic_system_errorsE"]
    fn make_basic_system_error_code(err: i32) -> ErrorCode;
    #[link_name = "_ZTVSt12system_error"]
    static VTABLE_STD_SYSTEM_ERROR: [*const u8; 0];
    #[link_name = "_ZTISt12system_error"]
    static TYPEINFO_STD_SYSTEM_ERROR: u8;
    #[link_name = "_ZNSt12system_errorD1Ev"]
    fn std_system_error_d1(this: *mut u8);
}
extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn std_runtime_error_c2(this: *mut u8, what: *const u8);
}

unsafe extern "C" fn d_std_system_error(p: *mut u8) {
    std_system_error_d1(p)
}

#[inline]
unsafe fn sptr(s: *mut u8) -> *mut *mut u8 {
    s.add(L::StdString_ptr) as *mut *mut u8
}
#[inline]
unsafe fn slen(s: *mut u8) -> *mut usize {
    s.add(L::StdString_len) as *mut usize
}
#[inline]
unsafe fn scap(s: *mut u8) -> *mut usize {
    s.add(L::StdString_heap_capacity) as *mut usize
}
#[inline]
unsafe fn local(s: *mut u8) -> *mut u8 {
    s.add(L::StdString_local_buf)
}
#[inline]
unsafe fn is_local(s: *mut u8) -> bool {
    *sptr(s) == local(s)
}

unsafe fn init_empty(s: *mut u8) {
    *sptr(s) = local(s);
    *slen(s) = 0;
    *local(s) = 0;
}

/// `s = cstr` on an empty SSO string.
unsafe fn assign_cstr_to_empty(s: *mut u8, c: *const u8) {
    let n = strlen(c);
    let p = if n <= L::StdString_local_capacity {
        local(s)
    } else {
        // _M_create(n, 15): grow to at least twice the old capacity.
        let mut cap = n;
        if cap < 2 * L::StdString_local_capacity {
            cap = 2 * L::StdString_local_capacity;
        }
        let p = operator_new(cap + 1);
        *sptr(s) = p;
        *scap(s) = cap;
        p
    };
    if n != 0 {
        core::ptr::copy_nonoverlapping(c, p, n);
    }
    *slen(s) = n;
    *p.add(n) = 0;
}

/// libstdc++ `basic_string::operator=(basic_string&&)` (std::allocator).
unsafe fn move_assign(d: *mut u8, s: *mut u8) {
    if is_local(s) {
        if d != s {
            let n = *slen(s);
            if n != 0 {
                if n == 1 {
                    **sptr(d) = **sptr(s);
                } else {
                    core::ptr::copy_nonoverlapping(*sptr(s), *sptr(d), n);
                }
            }
            *slen(d) = n;
            *(*sptr(d)).add(n) = 0;
        }
    } else {
        let mut data: *mut u8 = core::ptr::null_mut();
        let mut cap = 0usize;
        if !is_local(d) {
            data = *sptr(d);
            cap = *scap(d);
        }
        *sptr(d) = *sptr(s);
        *slen(d) = *slen(s);
        *scap(d) = *scap(s);
        if !data.is_null() {
            *sptr(s) = data;
            *scap(s) = cap;
        } else {
            *sptr(s) = local(s);
        }
    }
    // __str.clear()
    *slen(s) = 0;
    **sptr(s) = 0;
}

/// `PlatformInfo info_3`, destroyed (reverse member order) on any exit.
#[repr(C, align(8))]
struct Info3([u8; S * FIELDS]);
impl Info3 {
    fn field(&mut self, i: usize) -> *mut u8 {
        unsafe { self.0.as_mut_ptr().add(i * S) }
    }
}
impl Drop for Info3 {
    fn drop(&mut self) {
        for i in (0..FIELDS).rev() {
            unsafe { std_string_dispose(self.field(i)) }
        }
    }
}

#[cold]
unsafe fn throw_uname_error(err: i32) -> ! {
    let ec = make_basic_system_error_code(err);
    let pe = PendingException::new(L::StdSystemError_SIZE);
    let e = pe.ptr();
    // ec.message(): category vtable slot 4 (after D1, D0, name, _M_message).
    let mut msg = [0u8; S];
    let m = msg.as_mut_ptr();
    let message: unsafe extern "C-unwind" fn(*mut u8, *const *const usize, i32) -> *mut u8 =
        core::mem::transmute(*(*ec.cat).add(4));
    message(m, ec.cat, ec.value);
    struct Disp(*mut u8);
    impl Drop for Disp {
        fn drop(&mut self) {
            unsafe { std_string_dispose(self.0) }
        }
    }
    let d = Disp(m);
    std_runtime_error_c2(e, m);
    drop(d);
    *(e as *mut *const u8) = (&raw const VTABLE_STD_SYSTEM_ERROR).cast::<u8>().wrapping_add(16);
    (e.add(L::StdSystemError_code) as *mut i32).write(ec.value);
    (e.add(L::StdSystemError_code + 8) as *mut *const *const usize).write(ec.cat);
    pe.throw(&raw const TYPEINFO_STD_SYSTEM_ERROR, d_std_system_error)
}

/// `void util::get_platform_info(PlatformInfo&)`
#[export_name = "_ZN5realm4util17get_platform_infoERNS0_12PlatformInfoE"]
pub unsafe extern "C-unwind" fn get_platform_info(info: *mut u8) {
    let mut uts = [0u8; UTS_LEN * 6];
    if uname(uts.as_mut_ptr()) == -1 {
        throw_uname_error(*__errno_location());
    }
    let mut info3 = Info3([0; S * FIELDS]);
    for i in 0..FIELDS {
        init_empty(info3.field(i));
    }
    assign_cstr_to_empty(info3.field(0), b"Linux\0".as_ptr());
    // sysname, release, version, machine (utsname fields 0, 2, 3, 4).
    for (i, f) in [(1usize, 0usize), (2, 2), (3, 3), (4, 4)] {
        assign_cstr_to_empty(info3.field(i), uts.as_ptr().add(f * UTS_LEN));
    }
    for i in 0..FIELDS {
        move_assign(info.add(i * S), info3.field(i));
    }
    // info3 is destroyed here.
}
