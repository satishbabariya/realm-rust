//! Port of `realm/util/to_string.cpp`: `util::Printable` (the StringData
//! constructor, `print`, `print_all`, `str`) and both `util::format`
//! overloads.
//!
//! `Printable` is `{ Type m_type; union { uintmax_t; intmax_t; double;
//! string_view; Callback{data, fn}; }; }`, 24 bytes.
//!
//! The streams are libstdc++'s own: `std::stringstream` /
//! `std::ostringstream` are built and destroyed through the out-of-line
//! members that libstdc++ exports for its explicit `char` instantiations,
//! and all output goes through the same `std::ostream` members the C++
//! calls (`write`, `put`, `__ostream_insert`, `_M_insert<T>`). The heap
//! traffic (stringbuf growth, the `str()` copy) is therefore the C++'s own,
//! which matters here: `format` runs in every trace before the file is
//! written, and heap history can reach the file (see JOURNAL, "oracle heap
//! leak").
//!
//! Deviations:
//! * The file-static `std::locale locale_classic = std::locale::classic()`
//!   is not kept. `imbue` is passed `std::locale::classic()` directly; imbue
//!   copies its argument, so the stream ends up with the same locale. The
//!   classic locale's reference count is one lower for the process lifetime.
//! * `REALM_ASSERT`s in `format` are compiled out in this build
//!   (`REALM_ENABLE_ASSERTIONS=OFF`), so C++ reads outside the list for a `%N`
//!   without a value. Rust aborts there.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;

use crate::abi::layout as L;
use crate::cxx::{CxxObj, StdStringObj};
use crate::libstdcxx::StdString;
use crate::memory_output_stream::{ios_of, Ios};
use crate::printable::PrintableView;
use crate::types::{Printable, StringData};

const _: () = assert!(L::StringView_len_then_ptr);
const _: () = {
    assert!(size_of::<Printable>() == L::Printable_SIZE);
    assert!(Printable::BOOL == L::Printable_Type_Bool);
    assert!(Printable::INT == L::Printable_Type_Int);
    assert!(Printable::UINT == L::Printable_Type_Uint);
    assert!(Printable::DOUBLE == L::Printable_Type_Double);
    assert!(Printable::STRING == L::Printable_Type_String);
    assert!(Printable::CALLBACK == L::Printable_Type_Callback);
};

/// A constructed `std::ostream`.
pub(crate) type Ostream = u8;

extern "C-unwind" {
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    pub(crate) fn ostream_insert(out: *mut Ostream, s: *const u8, n: isize) -> *mut Ostream;
    #[link_name = "_ZNSo5writeEPKcl"]
    fn ostream_write(out: *mut Ostream, s: *const u8, n: isize) -> *mut Ostream;
    #[link_name = "_ZNSo3putEc"]
    pub(crate) fn ostream_put(out: *mut Ostream, c: i32) -> *mut Ostream;
    #[link_name = "_ZNSolsEi"]
    pub(crate) fn ostream_insert_int(out: *mut Ostream, v: i32) -> *mut Ostream;
    #[link_name = "_ZNSo9_M_insertImEERSoT_"]
    pub(crate) fn ostream_insert_ulong(out: *mut Ostream, v: u64) -> *mut Ostream;
    #[link_name = "_ZNSo9_M_insertIlEERSoT_"]
    pub(crate) fn ostream_insert_long(out: *mut Ostream, v: i64) -> *mut Ostream;
    #[link_name = "_ZSt4endlIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_"]
    fn ostream_endl(out: *mut Ostream) -> *mut Ostream;
    #[link_name = "_ZNSo9_M_insertIdEERSoT_"]
    pub(crate) fn ostream_insert_double(out: *mut Ostream, v: f64) -> *mut Ostream;
    #[link_name = "_ZNSo9_M_insertIPKvEERSoT_"]
    fn ostream_insert_pointer(out: *mut Ostream, v: *const u8) -> *mut Ostream;

    #[link_name = "_ZNSt7__cxx1118basic_stringstreamIcSt11char_traitsIcESaIcEEC1Ev"]
    pub(crate) fn stringstream_ctor(this: *mut u8);
    #[link_name = "_ZNSt7__cxx1118basic_stringstreamIcSt11char_traitsIcESaIcEED1Ev"]
    fn stringstream_dtor(this: *mut u8);
    #[link_name = "_ZNKSt7__cxx1118basic_stringstreamIcSt11char_traitsIcESaIcEE3strEv"]
    pub(crate) fn stringstream_str(ret: *mut u8, this: *const u8);
    #[link_name = "_ZNSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEEC1Ev"]
    pub(crate) fn ostringstream_ctor(this: *mut u8);
    #[link_name = "_ZNSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEED1Ev"]
    fn ostringstream_dtor(this: *mut u8);
    #[link_name = "_ZNKSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEE3strEv"]
    pub(crate) fn ostringstream_str(ret: *mut u8, this: *const u8);
}

/// A constructed `std::ostream`, which Rust sees only by reference.
#[repr(C)]
pub struct OStream([u8; 0]);

impl OStream {
    /// # Safety
    /// `stream` must be a constructed `std::ostream` that nothing else uses during `'a`.
    pub(crate) unsafe fn from_raw<'a>(stream: *mut Ostream) -> &'a mut OStream {
        // SAFETY: same contract.
        unsafe { &mut *stream.cast() }
    }

    /// Runs `f` with `std::cout`.
    pub(crate) fn with_cout<R>(f: impl FnOnce(&mut Self) -> R) -> R {
        extern "C" {
            #[link_name = "_ZSt4cout"]
            static mut COUT: Ostream;
        }
        // SAFETY: libstdc++ constructs the stream before any other code runs, and allows other
        // users. This type has no bytes, so the reference excludes nothing.
        f(unsafe { Self::from_raw(&raw mut COUT) })
    }

    /// Runs `f` with `std::cerr`.
    pub(crate) fn with_cerr<R>(f: impl FnOnce(&mut Self) -> R) -> R {
        extern "C" {
            #[link_name = "_ZSt4cerr"]
            static mut CERR: Ostream;
        }
        // SAFETY: as for `with_cout`.
        f(unsafe { Self::from_raw(&raw mut CERR) })
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut Ostream {
        (&raw mut *self).cast()
    }

    /// The format state.
    pub(crate) fn ios(&mut self) -> &mut Ios {
        // SAFETY: the stream is constructed (the type's invariant).
        unsafe { ios_of(self.as_mut_ptr()) }
    }

    /// `out << bytes`.
    pub(crate) fn write(&mut self, bytes: &[u8]) -> &mut Self {
        // SAFETY: as in `ios`.
        unsafe { insert_bytes(self.as_mut_ptr(), bytes) }; // Throws
        self
    }

    /// `out << c`.
    pub(crate) fn put(&mut self, c: u8) -> &mut Self {
        // SAFETY: as in `ios`.
        unsafe { insert_char(self.as_mut_ptr(), c) }; // Throws
        self
    }

    /// `out << int`.
    pub(crate) fn int(&mut self, v: i32) -> &mut Self {
        // SAFETY: as in `ios`.
        unsafe { ostream_insert_int(self.as_mut_ptr(), v) }; // Throws
        self
    }

    /// `out << long`.
    pub(crate) fn long(&mut self, v: i64) -> &mut Self {
        // SAFETY: as in `ios`.
        unsafe { ostream_insert_long(self.as_mut_ptr(), v) }; // Throws
        self
    }

    /// `out << unsigned long`.
    pub(crate) fn ulong(&mut self, v: u64) -> &mut Self {
        // SAFETY: as in `ios`.
        unsafe { ostream_insert_ulong(self.as_mut_ptr(), v) }; // Throws
        self
    }

    /// `out << std::hex << long << std::dec`.
    pub(crate) fn hex(&mut self, v: i64) -> &mut Self {
        self.ios().set_flags(Ios::BASEFIELD, Ios::HEX);
        self.long(v); // Throws
        self.ios().set_flags(Ios::BASEFIELD, Ios::DEC);
        self
    }

    /// `out << pointer`.
    pub(crate) fn pointer<T>(&mut self, v: *const T) -> &mut Self {
        // SAFETY: as in `ios`. This only prints the address.
        unsafe { ostream_insert_pointer(self.as_mut_ptr(), v.cast()) }; // Throws
        self
    }

    /// `out << StringData`, where null is `None`.
    pub(crate) fn string_data(&mut self, string: Option<&[u8]>) -> &mut Self {
        match string {
            None => {
                self.write(b"<null>"); // Throws
            }
            Some(bytes) => {
                for &c in bytes {
                    self.put(c); // Throws
                }
            }
        }
        self
    }

    /// `out << std::endl`.
    pub(crate) fn endl(&mut self) -> &mut Self {
        // SAFETY: as in `ios`.
        unsafe { ostream_endl(self.as_mut_ptr()) }; // Throws
        self
    }

    /// `out << double`.
    pub(crate) fn double(&mut self, v: f64) -> &mut Self {
        // SAFETY: as in `ios`.
        unsafe { ostream_insert_double(self.as_mut_ptr(), v) }; // Throws
        self
    }
}

/// `std::ostringstream out; write(out); return out.str();`. The result of `write` is dropped before
/// the stream, as a local that is declared after it.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
pub(crate) unsafe fn ostringstream_str_of<T>(ret: *mut StdString, write: impl FnOnce(&mut OStream) -> T) {
    let mut stream = CxxObj::<OSTRINGSTREAM_WORDS>::new();
    // SAFETY: same contract. The guard has room for the stream, which stays in place.
    unsafe {
        ostringstream_ctor(stream.ptr()); // Throws
        stream.constructed(destroy_ostringstream);
        let local = write(OStream::from_raw(stream.ptr().add(L::StdOstringstream_ostream))); // Throws
        ostringstream_str(ret.cast(), stream.ptr()); // Throws
        drop(local);
        release_ostringstream_buf(stream.ptr());
    }
}

/// `std::stringstream out; write(out); return out.str();`
///
/// # Safety
/// As for [`ostringstream_str_of`].
pub(crate) unsafe fn stringstream_str_of(ret: *mut StdString, write: impl FnOnce(&mut OStream)) {
    // SAFETY: same contract.
    unsafe { with_stringstream(ret, write, true) } // Throws
}

/// [`stringstream_str_of`] for C++ code that calls the destructor of the stream, instead of having
/// it inline. That frees the buffer without its size.
///
/// # Safety
/// As for [`ostringstream_str_of`].
pub(crate) unsafe fn stringstream_str_of_outlined(ret: *mut StdString, write: impl FnOnce(&mut OStream)) {
    // SAFETY: same contract.
    unsafe { with_stringstream(ret, write, false) } // Throws
}

/// # Safety
/// As for [`ostringstream_str_of`].
unsafe fn with_stringstream(ret: *mut StdString, write: impl FnOnce(&mut OStream), is_inline: bool) {
    let mut stream = CxxObj::<STRINGSTREAM_WORDS>::new();
    // SAFETY: same contract. The guard has room for the stream, which stays in place.
    unsafe {
        stringstream_ctor(stream.ptr()); // Throws
        stream.constructed(destroy_stringstream);
        write(OStream::from_raw(stream.ptr().add(L::StdStringstream_ostream))); // Throws
        stringstream_str(ret.cast(), stream.ptr()); // Throws
        if is_inline {
            release_stringstream_buf(stream.ptr());
        }
    }
}

/// Calls `f` with what `write` writes to a `std::ostringstream`, which is destroyed after `f`.
pub(crate) fn with_ostringstream_str<R>(write: impl FnOnce(&mut OStream), f: impl FnOnce(&StdString) -> R) -> R {
    let mut stream = CxxObj::<OSTRINGSTREAM_WORDS>::new();
    // SAFETY: the guard has room for the stream, which stays in place.
    unsafe {
        ostringstream_ctor(stream.ptr()); // Throws
        stream.constructed(destroy_ostringstream);
        write(OStream::from_raw(stream.ptr().add(L::StdOstringstream_ostream))); // Throws
        let result = with_built(|string| ostringstream_str(string.cast(), stream.ptr()), |string| f(string)); // Throws
        release_ostringstream_buf(stream.ptr());
        result
    }
}

/// Calls `f` with what `write` writes to a `std::stringstream`, which is destroyed after `f`.
pub(crate) fn with_stringstream_str<R>(write: impl FnOnce(&mut OStream), f: impl FnOnce(&[u8]) -> R) -> R {
    let mut stream = CxxObj::<STRINGSTREAM_WORDS>::new();
    // SAFETY: the guard has room for the stream, which stays in place.
    unsafe {
        stringstream_ctor(stream.ptr()); // Throws
        stream.constructed(destroy_stringstream);
        write(OStream::from_raw(stream.ptr().add(L::StdStringstream_ostream))); // Throws
        let result = with_built_string(|string| stringstream_str(string.cast(), stream.ptr()), f); // Throws
        release_stringstream_buf(stream.ptr());
        result
    }
}

/// `out << bytes`: `__ostream_insert`, which pads to the width that is set.
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
unsafe fn insert_bytes(out: *mut Ostream, bytes: &[u8]) {
    // SAFETY: same contract.
    unsafe { ostream_insert(out, bytes.as_ptr(), bytes.len() as isize) }; // Throws
}

/// `out << const char*` (non-null): `__ostream_insert(out, s, strlen(s))`.
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
pub(crate) unsafe fn insert_cstr(out: *mut Ostream, s: &CStr) -> *mut Ostream {
    // SAFETY: same contract.
    unsafe { insert_bytes(out, s.to_bytes()) }; // Throws
    out
}

/// libstdc++'s `operator<<(basic_ostream<char>&, char)`: padded insert when a
/// width is set, otherwise `put`.
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
pub(crate) unsafe fn insert_char(out: *mut Ostream, c: u8) -> *mut Ostream {
    // SAFETY: same contract.
    unsafe {
        if ios_of(out).width() != 0 {
            insert_bytes(out, &[c]); // Throws
        } else {
            ostream_put(out, i32::from(c as i8)); // Throws
        }
    }
    out
}

/// `~ostringstream()`.
///
/// # Safety
/// `p` must be a constructed `std::ostringstream` that is not used again.
pub(crate) unsafe fn destroy_ostringstream(p: *mut u8) {
    // SAFETY: same contract.
    unsafe { ostringstream_dtor(p) }
}

/// `~stringstream()`.
///
/// # Safety
/// `p` must be a constructed `std::stringstream` that is not used again.
pub(crate) unsafe fn destroy_stringstream(p: *mut u8) {
    // SAFETY: same contract.
    unsafe { stringstream_dtor(p) }
}

/// On their normal exit paths the C++ functions inline the string streams'
/// destructors, which free the stringbuf's buffer with a sized `operator
/// delete`; libstdc++'s out-of-line destructor (which the C++ calls only
/// while unwinding) uses the unsized one. Before a normal-path destruction,
/// free the buffer the inlined way (it is the destructor's only
/// deallocation) and leave an empty local string for the library destructor.
///
/// # Safety
/// `p` must be a constructed `std::ostringstream` that is only destroyed after this.
pub(crate) unsafe fn release_ostringstream_buf(p: *mut u8) {
    // SAFETY: same contract.
    unsafe { release_stringbuf_string(p.add(L::StdOstringstream_rdbuf)) }
}

/// As [`release_ostringstream_buf`].
///
/// # Safety
/// `p` must be a constructed `std::stringstream` that is only destroyed after this.
pub(crate) unsafe fn release_stringstream_buf(p: *mut u8) {
    // SAFETY: same contract.
    unsafe { release_stringbuf_string(p.add(L::StdStringstream_rdbuf)) }
}

/// # Safety
/// `buf` must be a constructed `std::stringbuf` that is only destroyed after this.
unsafe fn release_stringbuf_string(buf: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        let string = buf.add(L::StdStringbuf_M_string).cast::<StdString>();
        StdString::destroy(string);
        StdString::construct_from(string, b"");
    }
}

pub(crate) const OSTRINGSTREAM_WORDS: usize = L::StdOstringstream_SIZE / 8;
pub(crate) const STRINGSTREAM_WORDS: usize = L::StdStringstream_SIZE / 8;

/// `out << std::quoted(sv)` (libstdc++ `__detail::operator<<` for a
/// `_Quoted_string<string_view>`): build `"..."` with `\` escapes in a local
/// `ostringstream`, then insert its `str()`.
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
unsafe fn insert_quoted(out: *mut Ostream, s: &[u8]) {
    const DELIM: u8 = b'"';
    const ESCAPE: u8 = b'\\';
    let mut stream = CxxObj::<OSTRINGSTREAM_WORDS>::new();
    let mut text = StdStringObj::new();
    // SAFETY: same contract. Both guards have room for their object, which stays in place.
    unsafe {
        let stream_ptr = stream.ptr();
        ostringstream_ctor(stream_ptr); // Throws
        stream.constructed(destroy_ostringstream);
        let quoted = stream_ptr.add(L::StdOstringstream_ostream);
        insert_char(quoted, DELIM); // Throws
        for &c in s {
            if c == DELIM || c == ESCAPE {
                insert_char(quoted, ESCAPE); // Throws
            }
            insert_char(quoted, c); // Throws
        }
        insert_char(quoted, DELIM); // Throws
        text.construct(|text| {
            ostringstream_str(text, stream_ptr); // Throws
        });
        insert_bytes(out, text.string().as_bytes()); // Throws
        text.destroy();
        release_ostringstream_buf(stream_ptr);
    }
}

/// `Printable::Printable(StringData)`.
///
/// # Safety
/// `this` must be writable. The `Printable` borrows the string.
#[export_name = "_ZN5realm4util9PrintableC1ENS_10StringDataE"]
pub unsafe extern "C" fn printable_ctor_c1(this: *mut Printable, data: *const u8, size: usize) {
    // SAFETY: same contract.
    unsafe { this.write(string_printable(StringData { data, size })) }
}

/// The base object constructor, which is the same.
///
/// # Safety
/// As for [`printable_ctor_c1`].
#[export_name = "_ZN5realm4util9PrintableC2ENS_10StringDataE"]
pub unsafe extern "C" fn printable_ctor_c2(this: *mut Printable, data: *const u8, size: usize) {
    // SAFETY: same contract.
    unsafe { printable_ctor_c1(this, data, size) }
}

/// `Printable(StringData)`: null is `<null>`. A `StringData` does not say how long its string lives,
/// so nothing checks `'a`.
pub(crate) fn string_printable<'a>(string: StringData) -> Printable<'a> {
    if string.is_null() {
        return Printable::bytes(b"<null>");
    }
    // SAFETY: the callers give strings that are in the file, or that their own caller keeps.
    unsafe { Printable::text(string) }
}

/// `void Printable::print(std::ostream&, bool quote) const`.
///
/// # Safety
/// `this` must be a `Printable` whose value still exists, and `out` a constructed
/// `std::ostream`.
#[export_name = "_ZNK5realm4util9Printable5printERSob"]
pub unsafe extern "C-unwind" fn printable_print(this: *const Printable, out: *mut Ostream, quote: i32) {
    type Print = unsafe extern "C-unwind" fn(*mut Ostream, *const u8);
    let quote = quote as u8 != 0;
    // SAFETY: same contract. A callback takes the stream and its data.
    unsafe {
        let out = OStream::from_raw(out);
        match (*this).view() {
            Some(PrintableView::Bool(v)) => {
                out.write(if v { b"true" } else { b"false" }); // Throws
            }
            Some(PrintableView::Uint(v)) => {
                out.ulong(v); // Throws
            }
            Some(PrintableView::Int(v)) => {
                out.long(v); // Throws
            }
            Some(PrintableView::Double(v)) => {
                out.double(v); // Throws
            }
            Some(PrintableView::Str(text)) => {
                let bytes = text.as_bytes().unwrap_or_default();
                if quote {
                    insert_quoted(out.as_mut_ptr(), bytes); // Throws
                } else {
                    out.write(bytes); // Throws
                }
            }
            Some(PrintableView::Callback(data, print)) => {
                core::mem::transmute::<usize, Print>(print)(out.as_mut_ptr(), data); // Throws
            }
            None => {}
        }
    }
}

/// The values of a `std::initializer_list<Printable>`.
///
/// # Safety
/// `len` values must be readable at `data`, if `len` is not 0.
unsafe fn printables<'a>(data: *const Printable<'a>, len: usize) -> &'a [Printable<'a>] {
    if len == 0 {
        return &[];
    }
    // SAFETY: same contract.
    unsafe { core::slice::from_raw_parts(data, len) }
}

/// `static void Printable::print_all(std::ostream&, const
/// std::initializer_list<Printable>&, bool quote)`.
///
/// # Safety
/// `out` must be a constructed `std::ostream`, and `values` the address and length of
/// an array of `Printable`s whose values still exist.
#[export_name = "_ZN5realm4util9Printable9print_allERSoRKSt16initializer_listIS1_Eb"]
pub unsafe extern "C-unwind" fn printable_print_all(out: *mut Ostream, values: *const [usize; 2], quote: i32) {
    // SAFETY: same contract.
    unsafe {
        let [data, len] = *values;
        if len == 0 {
            return;
        }
        insert_cstr(out, c" ["); // Throws
        for (i, value) in printables(data as *const Printable, len).iter().enumerate() {
            if i != 0 {
                insert_cstr(out, c", "); // Throws
            }
            printable_print(value, out, quote); // Throws
        }
        insert_cstr(out, c"]"); // Throws
    }
}

/// `std::string Printable::str() const`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place. `this` must be
/// a `Printable` whose value still exists.
#[export_name = "_ZNK5realm4util9Printable3strB5cxx11Ev"]
pub unsafe extern "C-unwind" fn printable_str(ret: *mut u8, this: *const Printable) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        ostringstream_str_of(ret.cast(), |out| {
            out.ios().imbue_classic(); // Throws
            out.ios().set_exceptions(L::IosBase_failbit_badbit); // Throws
            printable_print(this, out.as_mut_ptr(), 1); // Throws
        });
    }
    ret
}

/// `void format(std::ostream&, const char* fmt, std::initializer_list<Printable>)`.
///
/// `%N` in the format is the value with that number, from 1, and `%%` is a `%`.
///
/// # Safety
/// `os` must be a constructed `std::ostream`, `fmt` a C string, and `values` the address
/// of `len` `Printable`s whose values still exist.
#[export_name = "_ZN5realm4util6formatERSoPKcSt16initializer_listINS0_9PrintableEE"]
pub unsafe extern "C-unwind" fn format_to(
    os: *mut Ostream,
    fmt: *const u8,
    values: *const Printable,
    len: usize,
) {
    // SAFETY: same contract.
    unsafe {
        let values = printables(values, len);
        let mut fmt = CStr::from_ptr(fmt.cast()).to_bytes();
        while !fmt.is_empty() {
            let Some(percent) = fmt.iter().position(|&c| c == b'%') else {
                insert_bytes(os, fmt); // Throws
                break;
            };
            ostream_write(os, fmt.as_ptr(), percent as isize); // Throws
            fmt = &fmt[percent + 1..];
            if let Some(rest) = fmt.strip_prefix(b"%") {
                insert_char(os, b'%'); // Throws
                fmt = rest;
                continue;
            }
            let digits = fmt.iter().take_while(|c| c.is_ascii_digit()).count();
            let number = fmt[..digits].iter().fold(0usize, |n, c| n.wrapping_mul(10).wrapping_add((c - b'0').into()));
            fmt = &fmt[digits..];
            printable_print(&values[number.wrapping_sub(1)], os, 0); // Throws
        }
    }
}

/// `std::string format(const char* fmt, std::initializer_list<Printable>)`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place. The rest is as
/// for [`format_to`].
#[export_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
pub unsafe extern "C-unwind" fn format(
    ret: *mut u8,
    fmt: *const u8,
    values: *const Printable,
    len: usize,
) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        stringstream_str_of(ret.cast(), |out| {
            out.ios().imbue_classic(); // Throws
            format_to(out.as_mut_ptr(), fmt, values, len); // Throws
        });
    }
    ret
}

/// `util::format(fmt, args...)`
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
pub(crate) unsafe fn format_into(ret: *mut StdString, fmt: &CStr, args: &[Printable]) {
    // SAFETY: same contract. The arguments borrow what they print.
    unsafe { format(ret.cast(), fmt.as_ptr().cast(), args.as_ptr(), args.len()) }; // Throws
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

/// Calls `f` with `util::format(fmt, args...)`.
pub(crate) fn with_format<R>(fmt: &CStr, args: &[Printable], f: impl FnOnce(&[u8]) -> R) -> R {
    // SAFETY: this constructs the string.
    unsafe { with_built_string(|string| format_into(string, fmt, args), f) } // Throws
}
