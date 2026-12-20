//! Port of `upstream/src/realm/util/bson/regular_expression.cpp`:
//! `bson::RegularExpression`'s two constructors, `pattern()`, `options()` and
//! `operator<<(ostream&, const Option&)`.
//!
//! Layout: `std::string m_pattern` @0, `Option m_options` (int) @32. The
//! `pattern` constructor parameter is a by-value `std::string`, which the
//! Itanium ABI passes as a pointer to the caller's temporary (the caller
//! destroys it). `m_pattern` is copy-constructed (capacity == length) before
//! the options are folded, so an invalid option char frees it again while
//! `std::runtime_error("invalid regex option type")` propagates.
//! `operator<<` re-reads the option through the reference after each insert,
//! as the oracle does.

#![allow(clashing_extern_declarations)]

use crate::abi::layout as L;
use crate::cxx::PendingException;
use crate::to_string::{insert_char, Ostream};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

const M_PATTERN: usize = 0;
const M_OPTIONS: usize = L::StdString_SIZE;

extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn runtime_error_ctor(p: *mut u8, what: *const u8);
}

extern "C" {
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn runtime_error_d1(p: *mut u8);
    #[link_name = "_ZTISt13runtime_error"]
    static TI_RUNTIME_ERROR: u8;
}

unsafe fn str_bytes<'a>(s: *const u8) -> &'a [u8] {
    let p = *(s.add(L::StdString_ptr) as *const *const u8);
    let n = *(s.add(L::StdString_len) as *const usize);
    core::slice::from_raw_parts(p, n)
}

#[cold]
unsafe fn throw_invalid_option() -> ! {
    let e = PendingException::new(L::StdRuntimeError_SIZE);
    runtime_error_ctor(e.ptr(), c"invalid regex option type".as_ptr().cast());
    e.throw(&raw const TI_RUNTIME_ERROR, runtime_error_d1)
}

fn option_char_to_option(c: u8) -> Option<i32> {
    match c {
        b'i' => Some(1),
        b'm' => Some(2),
        b's' => Some(4),
        b'x' => Some(8),
        _ => None,
    }
}

/// Destroys `m_pattern` if folding the options throws.
struct PatternGuard(*mut u8);
impl Drop for PatternGuard {
    fn drop(&mut self) {
        unsafe { std_string_dispose(self.0) }
    }
}

unsafe fn ctor_str(this: *mut u8, pattern: *const u8, options: *const u8) {
    std_string_from_bytes(this.add(M_PATTERN), str_bytes(pattern));
    let guard = PatternGuard(this.add(M_PATTERN));
    let mut opts = 0i32;
    for &c in str_bytes(options) {
        match option_char_to_option(c) {
            Some(o) => opts |= o,
            None => throw_invalid_option(),
        }
    }
    core::mem::forget(guard);
    *(this.add(M_OPTIONS) as *mut i32) = opts;
}

unsafe fn ctor_opt(this: *mut u8, pattern: *const u8, options: i32) {
    std_string_from_bytes(this.add(M_PATTERN), str_bytes(pattern));
    *(this.add(M_OPTIONS) as *mut i32) = options;
}

#[export_name = "_ZN5realm4bson17RegularExpressionC2ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKS7_"]
pub unsafe extern "C-unwind" fn regex_c2_str(this: *mut u8, pattern: *const u8, options: *const u8) {
    ctor_str(this, pattern, options)
}
#[export_name = "_ZN5realm4bson17RegularExpressionC1ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKS7_"]
pub unsafe extern "C-unwind" fn regex_c1_str(this: *mut u8, pattern: *const u8, options: *const u8) {
    ctor_str(this, pattern, options)
}
#[export_name = "_ZN5realm4bson17RegularExpressionC2ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS1_6OptionE"]
pub unsafe extern "C-unwind" fn regex_c2_opt(this: *mut u8, pattern: *const u8, options: i32) {
    ctor_opt(this, pattern, options)
}
#[export_name = "_ZN5realm4bson17RegularExpressionC1ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS1_6OptionE"]
pub unsafe extern "C-unwind" fn regex_c1_opt(this: *mut u8, pattern: *const u8, options: i32) {
    ctor_opt(this, pattern, options)
}

/// `const std::string pattern() const` (sret copy).
#[export_name = "_ZNK5realm4bson17RegularExpression7patternB5cxx11Ev"]
pub unsafe extern "C-unwind" fn regex_pattern(ret: *mut u8, this: *const u8) -> *mut u8 {
    std_string_from_bytes(ret, str_bytes(this.add(M_PATTERN)));
    ret
}

#[export_name = "_ZNK5realm4bson17RegularExpression7optionsEv"]
pub unsafe extern "C" fn regex_options(this: *const u8) -> i32 {
    *(this.add(M_OPTIONS) as *const i32)
}

#[export_name = "_ZN5realm4bsonlsERSoRKNS0_17RegularExpression6OptionE"]
pub unsafe extern "C-unwind" fn regex_option_insert(out: *mut Ostream, option: *const i32) -> *mut Ostream {
    for (bit, c) in [(1, b'i'), (2, b'm'), (4, b's'), (8, b'x')] {
        if core::ptr::read_volatile(option) & bit != 0 {
            insert_char(out, c);
        }
    }
    out
}
