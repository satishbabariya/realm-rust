//! Port of `upstream/src/realm/util/bson/regular_expression.cpp`:
//! `bson::RegularExpression`'s two constructors, `pattern()`, `options()` and
//! `operator<<(ostream&, const Option&)`.
//!
//! The `pattern` constructor parameter is a by-value `std::string`, which the
//! Itanium ABI passes as a pointer to the caller's temporary (the caller
//! destroys it). `m_pattern` is copy-constructed (capacity == length) before
//! the options are folded, so an invalid option char frees it again while
//! `std::runtime_error("invalid regex option type")` propagates.
//! `operator<<` re-reads the option through the reference after each insert,
//! as the oracle does.

#![allow(clashing_extern_declarations)]

use core::mem::{offset_of, size_of};

use crate::abi::layout as L;
use crate::cxx::{OnUnwind, PendingException};
use crate::libstdcxx::StdString;
use crate::to_string::{insert_char, Ostream};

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

/// `bson::RegularExpression`: the pattern, then the option flags.
#[repr(C)]
pub struct RegularExpression {
    pub(crate) pattern: StdString,
    pub(crate) options: i32,
}
const _: () = assert!(size_of::<RegularExpression>() == 40);
const _: () = assert!(offset_of!(RegularExpression, pattern) == 0);
const _: () = assert!(offset_of!(RegularExpression, options) == L::StdString_SIZE);

/// `RegularExpression::Option` flags with the letters that name them, in the
/// order in which they are printed.
const OPTIONS: [(i32, u8); 4] = [(1, b'i'), (2, b'm'), (4, b's'), (8, b'x')];

#[cold]
fn throw_invalid_option() -> ! {
    let e = PendingException::new(L::StdRuntimeError_SIZE);
    // SAFETY: the exception object has room for a `std::runtime_error`, which
    // is constructed before it is thrown with its own type and destructor.
    unsafe {
        runtime_error_ctor(e.ptr(), c"invalid regex option type".as_ptr().cast()); // Throws
        e.throw(&raw const TI_RUNTIME_ERROR, runtime_error_d1)
    }
}

/// The flags that the letters in `options` name.
///
/// Throws `std::runtime_error` for any other letter.
fn parse_options(options: &[u8]) -> i32 {
    options.iter().fold(0, |flags, &c| match OPTIONS.iter().find(|&&(_, letter)| letter == c) {
        Some(&(flag, _)) => flags | flag,
        None => throw_invalid_option(),
    })
}

/// `RegularExpression(const std::string pattern, const std::string& options)`
///
/// # Safety
/// `this` must be writable, and the object must stay in place.
#[export_name = "_ZN5realm4bson17RegularExpressionC2ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKS7_"]
pub unsafe extern "C-unwind" fn regex_c2_str(this: *mut RegularExpression, pattern: &StdString, options: &StdString) {
    // SAFETY: same contract. The guard destroys the constructed pattern if an
    // option is not valid.
    unsafe {
        let own_pattern = &raw mut (*this).pattern;
        StdString::construct_from(own_pattern, pattern.as_bytes()); // Throws
        let guard = OnUnwind::new(own_pattern, StdString::destroy);
        (&raw mut (*this).options).write(parse_options(options.as_bytes())); // Throws
        guard.disarm();
    }
}

/// The complete-object constructor, the same as [`regex_c2_str`].
///
/// # Safety
/// As for [`regex_c2_str`].
#[export_name = "_ZN5realm4bson17RegularExpressionC1ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKS7_"]
pub unsafe extern "C-unwind" fn regex_c1_str(this: *mut RegularExpression, pattern: &StdString, options: &StdString) {
    // SAFETY: same contract.
    unsafe { regex_c2_str(this, pattern, options) } // Throws
}

/// `RegularExpression(const std::string pattern, Option options)`
///
/// # Safety
/// `this` must be writable, and the object must stay in place.
#[export_name = "_ZN5realm4bson17RegularExpressionC2ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS1_6OptionE"]
pub unsafe extern "C-unwind" fn regex_c2_opt(this: *mut RegularExpression, pattern: &StdString, options: i32) {
    // SAFETY: same contract.
    unsafe {
        StdString::construct_from(&raw mut (*this).pattern, pattern.as_bytes()); // Throws
        (&raw mut (*this).options).write(options);
    }
}

/// The complete-object constructor, the same as [`regex_c2_opt`].
///
/// # Safety
/// As for [`regex_c2_opt`].
#[export_name = "_ZN5realm4bson17RegularExpressionC1ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS1_6OptionE"]
pub unsafe extern "C-unwind" fn regex_c1_opt(this: *mut RegularExpression, pattern: &StdString, options: i32) {
    // SAFETY: same contract.
    unsafe { regex_c2_opt(this, pattern, options) } // Throws
}

/// `const std::string pattern() const`: a copy, returned by hidden pointer.
///
/// # Safety
/// `ret` must be writable, and the string must stay in place.
#[export_name = "_ZNK5realm4bson17RegularExpression7patternB5cxx11Ev"]
pub unsafe extern "C-unwind" fn regex_pattern(ret: *mut StdString, this: &RegularExpression) -> *mut StdString {
    // SAFETY: same contract.
    unsafe { StdString::construct_from(ret, this.pattern.as_bytes()) }; // Throws
    ret
}

/// `Option options() const`
#[export_name = "_ZNK5realm4bson17RegularExpression7optionsEv"]
pub extern "C" fn regex_options(this: &RegularExpression) -> i32 {
    this.options
}

/// `operator<<(std::ostream&, const RegularExpression::Option&)`
///
/// # Safety
/// `out` must be a constructed `std::ostream`, and `option` must be readable.
#[export_name = "_ZN5realm4bsonlsERSoRKNS0_17RegularExpression6OptionE"]
pub unsafe extern "C-unwind" fn regex_option_insert(out: *mut Ostream, option: *const i32) -> *mut Ostream {
    for (flag, letter) in OPTIONS {
        // SAFETY: same contract.
        unsafe {
            if option.read_volatile() & flag != 0 {
                insert_char(out, letter); // Throws
            }
        }
    }
    out
}
