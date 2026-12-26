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
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::mem::MaybeUninit;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::basic_system_errors::make_error_code;
use crate::cxx::{PendingException, StdStringObj};
use crate::error_category::Message;
use crate::libstdcxx::StdString;
use crate::types::ErrorCode;
use crate::unicode::std_string_dispose;

/// glibc's `struct utsname`.
#[repr(C)]
struct Utsname {
    sysname: [u8; 65],
    nodename: [u8; 65],
    release: [u8; 65],
    version: [u8; 65],
    machine: [u8; 65],
    domainname: [u8; 65],
}

extern "C" {
    fn uname(buf: *mut Utsname) -> i32;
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
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEaSEOS4_"]
    fn string_move_assign(this: *mut u8, other: *mut u8) -> *mut u8;
}

/// `throw std::system_error(make_basic_system_error_code(err))`.
#[cold]
fn throw_uname_error(err: i32) -> ! {
    let code = make_error_code(err);
    let e = PendingException::new(L::StdSystemError_SIZE);
    let mut what = StdStringObj::new();
    // SAFETY: the storage has the size of the exception that is built in it: a
    // `std::runtime_error` with the vptr of the derived class, then the code. The typeinfo
    // and destructor are those of its class. Slot `ErrorCategory_vt_message` of a
    // category's vtable is `message`.
    unsafe {
        let category = code.category.cast::<u8>();
        vtable_fn::<Message>(category, L::ErrorCategory_vt_message)(what.ptr(), category, code.value); // Throws
        what.constructed(std_string_dispose);
        std_runtime_error_c2(e.ptr(), what.ptr()); // Throws
        what.destroy();
        let vptr = (&raw const VTABLE_STD_SYSTEM_ERROR).cast::<u8>().wrapping_add(16);
        e.ptr().cast::<*const u8>().write(vptr);
        e.ptr().add(L::StdSystemError_code).cast::<ErrorCode>().write(code);
        e.throw(&raw const TYPEINFO_STD_SYSTEM_ERROR, std_system_error_d1)
    }
}

fn text(field: &[u8; 65]) -> &[u8] {
    CStr::from_bytes_until_nul(field).unwrap_or_default().to_bytes()
}

/// What `std::string s; s = value;` constructs.
fn construct_assigned(s: &mut StdStringObj, value: &[u8]) {
    // SAFETY: the guard has room for the string, which stays in place.
    unsafe {
        StdString::construct_resized(s.ptr().cast(), value.len()).copy_from_slice(value); // Throws
        s.constructed(std_string_dispose);
    }
}

/// `void util::get_platform_info(PlatformInfo&)`. A `PlatformInfo` is five strings:
/// `osname`, `sysname`, `release`, `version` and `machine`.
#[export_name = "_ZN5realm4util17get_platform_infoERNS0_12PlatformInfoE"]
pub extern "C-unwind" fn get_platform_info(info: &mut [StdString; 5]) {
    let mut uts = MaybeUninit::<Utsname>::uninit();
    // SAFETY: `uname` initializes all fields, or fails.
    let uts = unsafe {
        if uname(uts.as_mut_ptr()) == -1 {
            throw_uname_error(std::io::Error::last_os_error().raw_os_error().unwrap_or(0));
        }
        uts.assume_init_ref()
    };
    let values = [b"Linux".as_slice(), text(&uts.sysname), text(&uts.release), text(&uts.version), text(&uts.machine)];

    let mut new_info = [const { StdStringObj::new() }; 5];
    for (s, value) in new_info.iter_mut().zip(values) {
        construct_assigned(s, value); // Throws
    }
    for (s, new) in info.iter_mut().zip(&mut new_info) {
        // SAFETY: both strings are constructed.
        unsafe { string_move_assign((&raw mut *s).cast(), new.ptr()) };
    }
    // The members of a C++ object are destroyed in reverse order.
    new_info.iter_mut().rev().for_each(StdStringObj::destroy);
}
