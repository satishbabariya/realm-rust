//! `util::format` and helpers for the strings that it makes (`realm/util/to_string.cpp`).
//!
//! C++ writes to a `std::stringstream`; here that is an [`OStream`].

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};

use crate::abi::layout as L;
use crate::cxx::{CxxObj, StdStringObj};
use crate::libstdcxx::StdString;
pub(crate) use crate::ostream::OStream;
use crate::types::{Printable, StringData};

/// `Printable(StringData)`: null is `<null>`. A `StringData` does not say how long its string lives,
/// so nothing checks `'a`.
pub(crate) fn string_printable<'a>(string: StringData) -> Printable<'a> {
    // SAFETY: the callers give strings that are in the file, or that their own caller keeps.
    Printable::string_data(unsafe { string.as_bytes() })
}

/// `format(out, fmt, args...)`: `%N` in the format is the value with that number, from 1, and `%%` is a `%`.
fn format_to(out: &mut OStream, fmt: &CStr, args: &[Printable]) {
    let mut fmt = fmt.to_bytes();
    while let Some(percent) = fmt.iter().position(|&c| c == b'%') {
        out.write(&fmt[..percent]);
        fmt = &fmt[percent + 1..];
        if let Some(rest) = fmt.strip_prefix(b"%") {
            out.put(b'%');
            fmt = rest;
            continue;
        }
        let digits = fmt.iter().take_while(|c| c.is_ascii_digit()).count();
        let number = fmt[..digits].iter().fold(0usize, |n, c| n.wrapping_mul(10).wrapping_add((c - b'0').into()));
        fmt = &fmt[digits..];
        args[number.wrapping_sub(1)].print(out, false); // Throws
    }
    out.write(fmt);
}

/// `util::format(fmt, args...)`
pub(crate) fn format(fmt: &CStr, args: &[Printable]) -> Vec<u8> {
    OStream::text_of(|out| format_to(out, fmt, args)) // Throws
}

/// Calls `f` with `util::format(fmt, args...)`.
pub(crate) fn with_format<R>(fmt: &CStr, args: &[Printable], f: impl FnOnce(&[u8]) -> R) -> R {
    f(&format(fmt, args)) // Throws
}

/// `util::format(fmt, args...)` as a `std::string`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
pub(crate) unsafe fn format_into(ret: *mut StdString, fmt: &CStr, args: &[Printable]) {
    // SAFETY: same contract.
    unsafe { StdString::construct_from(ret, &format(fmt, args)) } // Throws
}

/// `std::stringstream out; write(out); return out.str();`
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
pub(crate) unsafe fn written_into(ret: *mut StdString, write: impl FnOnce(&mut OStream)) {
    // SAFETY: same contract.
    unsafe { StdString::construct_from(ret, &OStream::text_of(write)) } // Throws
}

/// Calls `f` with the string that `construct` makes.
///
/// # Safety
/// `construct` must construct a `std::string` at its argument.
pub(crate) unsafe fn with_built_string<R>(construct: impl FnOnce(*mut StdString), f: impl FnOnce(&[u8]) -> R) -> R {
    // SAFETY: same contract.
    unsafe { with_built(construct, |string| f(string.as_bytes())) } // Throws
}

/// As [`with_built_string`], for an `f` that needs the string object.
///
/// # Safety
/// As for [`with_built_string`].
pub(crate) unsafe fn with_built<R>(construct: impl FnOnce(*mut StdString), f: impl FnOnce(&mut StdString) -> R) -> R {
    let mut string = StdStringObj::new();
    // SAFETY: same contract. The string stays in place.
    unsafe { string.construct(|string| construct(string.cast())) }; // Throws
    f(string.string()) // Throws
}

// --- For S2, which is still C++ -----------------------------------------------------------

/// A `util::Printable` that C++ made.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CxxPrintable {
    kind: i32,
    /// A number, the length of a text, or the data of a callback.
    a: u64,
    /// The address of a text, or of the function of a callback.
    b: u64,
}
const _: () = {
    assert!(size_of::<CxxPrintable>() == L::Printable_SIZE && L::StringView_len_then_ptr);
    assert!(core::mem::offset_of!(CxxPrintable, a) == L::Printable_m_uint);
    assert!(L::Printable_m_string_len == L::Printable_m_uint && L::Printable_m_callback_data == L::Printable_m_uint);
    assert!(core::mem::offset_of!(CxxPrintable, b) == L::Printable_m_callback_fn);
};

extern "C-unwind" {
    #[link_name = "_ZNSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEEC1Ev"]
    fn ostringstream_ctor(this: *mut u8);
    #[link_name = "_ZNSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEED1Ev"]
    fn ostringstream_dtor(this: *mut u8);
    #[link_name = "_ZNKSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEE3strEv"]
    fn ostringstream_str(ret: *mut u8, this: *const u8);
}

impl CxxPrintable {
    /// What a callback writes to a `std::ostringstream`.
    ///
    /// # Safety
    /// This must be a callback whose data still exists.
    unsafe fn callback_text(&self) -> Vec<u8> {
        type Print = unsafe extern "C-unwind" fn(*mut u8, *const u8);
        let mut stream = CxxObj::<{ L::StdOstringstream_SIZE / 8 }>::new();
        // SAFETY: same contract. The guard has room for the stream, which stays in place.
        unsafe {
            ostringstream_ctor(stream.ptr()); // Throws
            stream.constructed(|stream| ostringstream_dtor(stream));
            let print = core::mem::transmute::<usize, Print>(self.b as usize);
            print(stream.ptr().add(L::StdOstringstream_ostream), self.a as *const u8); // Throws
            with_built_string(|text| ostringstream_str(text.cast(), stream.ptr()), <[u8]>::to_vec) // Throws
        }
    }

    /// # Safety
    /// The value must still exist, and `callback` must be its text if it is a callback.
    unsafe fn printable<'a>(&self, callback: &'a [u8]) -> Printable<'a> {
        match self.kind {
            L::Printable_Type_Bool => Printable::Bool(self.a != 0),
            L::Printable_Type_Int => Printable::Int(self.a as i64),
            L::Printable_Type_Uint => Printable::Uint(self.a),
            L::Printable_Type_Double => Printable::Double(f64::from_bits(self.a)),
            // SAFETY: same contract.
            L::Printable_Type_String => unsafe {
                Printable::text(StringData { data: self.b as *const u8, size: self.a as usize })
            },
            _ => Printable::Text(callback),
        }
    }
}

/// `std::string util::format(const char* fmt, std::initializer_list<Printable>)`
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place. `fmt` must be a C string, and `values` the
/// address of `len` values that still exist.
#[export_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
pub unsafe extern "C-unwind" fn format_for_cxx(
    ret: *mut u8,
    fmt: *const c_char,
    values: *const CxxPrintable,
    len: usize,
) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        let values = if len == 0 { &[] } else { core::slice::from_raw_parts(values, len) };
        let text = |value: &CxxPrintable| match value.kind {
            L::Printable_Type_Callback => value.callback_text(), // Throws
            _ => Vec::new(),
        };
        let texts: Vec<_> = values.iter().map(text).collect();
        let args: Vec<_> = values.iter().zip(&texts).map(|(value, text)| value.printable(text)).collect();
        format_into(ret.cast(), CStr::from_ptr(fmt), &args); // Throws
    }
    ret
}
